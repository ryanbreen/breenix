//! Microsoft FAT specification, sections 3 through 6. Offsets start at
//! the beginning of the image. Clear metadata in 16 KiB chunks.
#![forbid(unsafe_code)]
mod admin;
pub use admin::admin;
use std::{
    fs::File,
    io::{Error, Result, Seek, SeekFrom, Write},
};
fn put(b: &mut [u8], p: usize, v: usize) {
    b[p..p + 2].copy_from_slice(&(v as u16).to_le_bytes())
}
fn put32(b: &mut [u8], p: usize, v: usize) {
    b[p..p + 4].copy_from_slice(&(v as u32).to_le_bytes())
}
fn write(f: &mut File, pos: usize, b: &[u8]) -> Result<()> {
    f.seek(SeekFrom::Start(pos as u64))?;
    f.write_all(b)
}

struct Layout {
    bits: usize,
    spc: usize,
    reserved: usize,
    root: usize,
    length: usize,
    clusters: usize,
}
impl Layout {
    fn new(total: usize, bits: usize, spc: usize) -> Option<Self> {
        let reserved = if bits == 32 { 32 } else { 1 };
        let root = if bits == 32 {
            0
        } else if total <= 5760 {
            14
        } else {
            32
        };
        // Find the smallest table addressing the clusters left after both copies.
        let available = total.checked_sub(reserved + root)?;
        let mut lo = 1;
        let mut hi = available / 2;
        while lo < hi {
            let mid = (lo + hi) / 2;
            if mid * 4096 >= ((available - 2 * mid) / spc + 2) * bits {
                hi = mid
            } else {
                lo = mid + 1
            }
        }
        let clusters = available.checked_sub(2 * lo)? / spc;
        if clusters < 1
            || (bits != 32 && lo > 65535)
            || clusters
                >= match bits {
                    12 => 4085,
                    16 => 65525,
                    _ => 0x0ffffff5,
                }
            || (bits == 16 && clusters < 4085)
        {
            return None;
        }
        Some(Self {
            bits,
            spc,
            reserved,
            root,
            length: lo,
            clusters,
        })
    }
}
pub struct Volume {
    pub bits: usize,
    pub clusters: usize,
}
pub fn format(
    f: &mut File,
    total: usize,
    width: Option<usize>,
    sectors: Option<usize>,
    label: &[u8],
    serial: u32,
) -> Result<Volume> {
    if !(64..=u32::MAX as usize).contains(&total) {
        // The reference's message (mkfs-msdos case too-small).
        return Err(Error::other(
            "Attempting to create a too small or a too large filesystem",
        ));
    }
    if total as u64 > f.metadata()?.len() / 512
        || label.len() > 11
        || label
            .iter()
            .any(|c| *c < 32 || b"\"*+,./:;<=>?[\\]|".contains(c))
        || label.first() == Some(&0xe5)
        || sectors.is_some_and(|s| !s.is_power_of_two() || s > 128)
    {
        return Err(Error::other("invalid FAT geometry or label"));
    }
    let mut candidates = Vec::new();
    for bits in [12, 16, 32] {
        if width.is_some_and(|w| w != bits) {
            continue;
        }
        for spc in [1, 2, 4, 8, 16, 32, 64, 128] {
            if sectors.is_some_and(|s| s != spc) {
                continue;
            }
            if let Some(l) = Layout::new(total, bits, spc) {
                if (bits != 32 || width.is_some() || l.clusters >= 65525)
                    && (bits != 12 || width.is_some() || sectors.is_some() || total <= 16384)
                {
                    candidates.push(l)
                }
            }
        }
    }
    let preferred = match total {
        0..=1_048_575 => 4,
        1_048_576..=16_777_216 => 8,
        16_777_217..=33_554_432 => 16,
        33_554_433..=67_108_864 => 32,
        _ => 64,
    };
    let Layout {
        bits,
        spc,
        reserved,
        root,
        length,
        clusters,
    } = candidates
        .into_iter()
        .min_by_key(|l| {
            let want_wide = total >= 1_048_576;
            (
                (l.bits == 32) != want_wide,
                l.spc < preferred,
                l.spc.abs_diff(preferred),
            )
        })
        .ok_or_else(|| Error::other("image size incompatible with FAT parameters"))?;
    let mut boot = [0; 512];
    let wide = bits == 32;
    boot[..3].copy_from_slice(&[0xeb, if wide { 0x58 } else { 0x3c }, 0x90]);
    boot[3..11].copy_from_slice(b"BREENIX ");
    put(&mut boot, 11, 512);
    boot[13] = spc as u8;
    put(&mut boot, 14, reserved);
    boot[16] = 2;
    put(&mut boot, 17, root * 16);
    if !wide && total < 65536 {
        put(&mut boot, 19, total)
    } else {
        put32(&mut boot, 32, total)
    }
    boot[21] = 0xf8;
    put(&mut boot, 24, 63);
    put(&mut boot, 26, 255);
    let ext = if wide {
        put32(&mut boot, 36, length);
        put32(&mut boot, 44, 2);
        put(&mut boot, 48, 1);
        put(&mut boot, 50, 6);
        64
    } else {
        put(&mut boot, 22, length);
        36
    };
    boot[ext] = 0x80;
    boot[ext + 2] = 0x29;
    put32(&mut boot, ext + 3, serial as usize);
    let mut name = [b' '; 11];
    name[..label.len()].copy_from_slice(label);
    let named = !label.iter().all(u8::is_ascii_whitespace) && name != *b"NO NAME    ";
    if !named {
        name = *b"NO NAME    "
    }
    boot[ext + 7..ext + 18].copy_from_slice(&name);
    boot[ext + 18..ext + 26].copy_from_slice(format!("FAT{bits}   ").as_bytes());
    boot[ext + 26..ext + 28].copy_from_slice(&[0xeb, 0xfe]);
    put(&mut boot, 510, 0xaa55);
    let dir = reserved + 2 * length;
    let mut left = 512 * (dir + if wide { spc } else { root });
    f.rewind()?;
    let zeros = [0; 16384];
    while left > 0 {
        let n = left.min(zeros.len());
        f.write_all(&zeros[..n])?;
        left -= n
    }
    if wide {
        let mut info = [0; 512];
        put32(&mut info, 0, 0x41615252);
        put32(&mut info, 484, 0x61417272);
        put32(&mut info, 488, clusters - 1);
        put32(&mut info, 492, if clusters > 1 { 3 } else { 0xffffffff });
        put(&mut info, 510, 0xaa55);
        write(f, 512, &info)?;
        write(f, 6 * 512, &boot)?;
        write(f, 7 * 512, &info)?;
    }
    let first: &[u8] = match bits {
        12 => &[248, 255, 255],
        16 => &[248, 255, 255, 255],
        _ => &[248, 255, 255, 15, 255, 255, 255, 15, 255, 255, 255, 15],
    };
    for offset in [reserved, reserved + length] {
        write(f, offset * 512, first)?
    }
    if named {
        let mut entry = [0; 32];
        entry[..11].copy_from_slice(&name);
        entry[11] = 8;
        write(f, dir * 512, &entry)?
    }
    write(f, 0, &boot)?;
    f.sync_all()?;
    Ok(Volume { bits, clusters })
}
