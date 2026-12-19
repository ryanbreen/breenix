//! Bounded image probes. Keep the exact signature bytes for wipefs.
#![forbid(unsafe_code)]
pub mod devices;
use bu_uuid::Uuid;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
};
pub fn image(path: &Path, write: bool) -> io::Result<File> {
    let reject = || io::Error::new(io::ErrorKind::InvalidInput, "expected a regular image file");
    if !fs::metadata(path)?.is_file() {
        return Err(reject());
    }
    let file = OpenOptions::new().read(true).write(write).open(path)?;
    if !file.metadata()?.is_file() {
        return Err(reject());
    }
    Ok(file)
}
#[derive(Clone, Debug)]
pub struct Signature {
    pub kind: &'static str,
    pub offset: u64,
    pub bytes: Vec<u8>,
    pub uuid: String,
    pub label: Vec<u8>,
    pub boot_label: Vec<u8>,
    pub cluster_bytes: u64,
    pub version: String,
    pub block: u64,
    pub blocks: u64,
    pub partition: bool,
}
fn signature(kind: &'static str, offset: u64, bytes: &[u8]) -> Signature {
    Signature {
        kind,
        offset,
        bytes: bytes.to_vec(),
        uuid: String::new(),
        label: Vec::new(),
        boot_label: Vec::new(),
        cluster_bytes: 0,
        version: String::new(),
        block: 0,
        blocks: 0,
        partition: matches!(kind, "dos" | "gpt" | "PMBR"),
    }
}
fn u16at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes(b[i..i + 2].try_into().unwrap())
}
fn u32at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}
fn label(b: &[u8]) -> Vec<u8> {
    let mut v = b.split(|&c| c == 0).next().unwrap_or_default().to_vec();
    while v.last() == Some(&b' ') {
        v.pop();
    }
    v
}
fn uuid(b: &[u8], guid: bool) -> String {
    let mut id: [u8; 16] = b[..16].try_into().unwrap();
    if id == [0; 16] {
        return String::new();
    }
    if guid {
        id[..4].reverse();
        id[4..6].reverse();
        id[6..8].reverse();
    }
    Uuid(id).to_string()
}
fn fat(b: &[u8]) -> Option<Signature> {
    let sector = u16at(b, 11);
    let cluster = b[13];
    let reserved = u16at(b, 14);
    let copies = b[16];
    if !matches!(sector, 512 | 1024 | 2048 | 4096)
        || !cluster.is_power_of_two()
        || reserved == 0
        || copies == 0
    {
        return None;
    }
    let mut total = u32::from(u16at(b, 19));
    if total == 0 {
        total = u32at(b, 32)
    }
    let mut sectors = u32::from(u16at(b, 22));
    let large = sectors == 0;
    if large {
        sectors = u32at(b, 36)
    }
    let root = (u32::from(u16at(b, 17)) * 32).div_ceil(u32::from(sector));
    let data = total
        .checked_sub(u32::from(reserved) + root)?
        .checked_sub(sectors.checked_mul(copies.into())?)?;
    if data == 0 || sectors == 0 {
        return None;
    }
    let (pos, mut version) = if large {
        (82, "FAT32")
    } else if data / u32::from(cluster) < 4085 {
        (54, "FAT12")
    } else {
        (54, "FAT16")
    };
    let magic = &b[pos..pos + 8];
    let mut sig = if matches!(magic, b"FAT32   " | b"FAT16   " | b"FAT12   ") {
        version = match magic {
            b"FAT32   " => "FAT32",
            b"FAT16   " => "FAT16",
            _ => "FAT12",
        };
        signature("vfat", pos as u64, magic)
    } else if b[510..512] == [85, 170] && matches!(b[0], 0xe9 | 0xeb) {
        signature("vfat", 510, &b[510..512])
    } else {
        return None;
    };
    sig.version = version.into();
    sig.block = sector.into();
    sig.blocks = total.into();
    sig.cluster_bytes = sig.block * u64::from(cluster);
    if matches!(b[pos - 16], 0x28 | 0x29) {
        let id = u32at(b, pos - 15);
        if id != 0 {
            sig.uuid = format!("{:04X}-{:04X}", id >> 16, id & 65535)
        }
        sig.label = label(&b[pos - 11..pos]);
        if sig.label == b"NO NAME" {
            sig.label.clear()
        }
    }
    sig.boot_label = sig.label.clone();
    Some(sig)
}

// FAT12/16 have a fixed root. Inspect the first root cluster on FAT32.
fn root_label(f: &mut (impl Read + Seek), b: &[u8], size: u64) -> io::Result<Option<Vec<u8>>> {
    let sector = u64::from(u16at(b, 11));
    let copies = u64::from(b[16]);
    let reserved = u64::from(u16at(b, 14));
    let sectors = u64::from(u16at(b, 22));
    let (start, len) = if sectors == 0 {
        let Some(index) = u32at(b, 44).checked_sub(2) else {
            return Ok(None);
        };
        let cluster = u64::from(b[13]);
        (
            reserved + copies * u64::from(u32at(b, 36)) + u64::from(index) * cluster,
            sector * cluster,
        )
    } else {
        (reserved + copies * sectors, u64::from(u16at(b, 17)) * 32)
    };
    let offset = start * sector;
    if offset + len > size {
        return Ok(None);
    }
    f.seek(SeekFrom::Start(offset))?;
    let mut buf = [0; 4096];
    let mut left = len as usize;
    while left > 0 {
        let n = left.min(buf.len());
        f.read_exact(&mut buf[..n])?;
        for entry in buf[..n].chunks_exact(32) {
            if entry[0] == 0 {
                return Ok(None);
            }
            if entry[0] != 0xe5 && entry[11] == 8 {
                return Ok(Some(label(&entry[..11])));
            }
        }
        left -= n;
    }
    Ok(None)
}
/// Read the first 80 KiB, bounded FAT root data, and selected backup sectors.
pub fn probe(f: &mut (impl Read + Seek)) -> io::Result<Vec<Signature>> {
    let size = f.seek(SeekFrom::End(0))?;
    f.rewind()?;
    let mut b = vec![0; size.min(81920) as usize];
    f.read_exact(&mut b)?;
    let mut out = Vec::new();
    if b.len() < 512 {
        return Ok(out);
    }
    if let Some(mut s) = fat(&b) {
        if let Some(name) = root_label(f, &b, size)? {
            s.label = name;
        }
        out.push(s.clone());
        for (offset, bytes) in [(0, &b[..1]), (510, &b[510..512])] {
            let present = if offset == 0 {
                matches!(b[0], 0xe9 | 0xeb)
            } else {
                bytes == [85, 170]
            };
            if present && offset != s.offset {
                out.push(Signature {
                    offset,
                    bytes: bytes.to_vec(),
                    ..s.clone()
                });
            }
        }
    }
    if b.len() >= 2048 {
        let sb = &b[1024..];
        if u16at(sb, 56) == 0xef53 && u32at(sb, 24) <= 6 {
            let kind = if u32at(sb, 96) & 0x2c0 != 0 || u32at(sb, 100) & 0x78 != 0 {
                "ext4"
            } else if u32at(sb, 92) & 4 != 0 {
                "ext3"
            } else {
                "ext2"
            };
            let mut s = signature(kind, 1080, &sb[56..58]);
            s.label = label(&sb[120..136]);
            s.uuid = uuid(&sb[104..], false);
            s.block = 1024 << u32at(sb, 24);
            s.blocks = u32at(sb, 4).into();
            s.version = format!("{}.{}", u32at(sb, 76), u16at(sb, 62));
            out.push(s);
        }
        let version = match u16at(sb, 16) {
            0x137f | 0x138f => "1",
            0x2468 | 0x2478 => "2",
            _ => "",
        };
        if !version.is_empty() && u16at(sb, 0) > 0 && u16at(sb, 4) > 0 && u16at(sb, 6) > 0 {
            let mut s = signature("minix", 1040, &sb[16..18]);
            s.version = version.into();
            s.block = 1024;
            out.push(s)
        }
    }
    if b.len() >= 34816 && &b[32769..32774] == b"CD001" {
        let mut s = signature("iso9660", 32769, b"CD001");
        s.label = label(&b[32808..32840]);
        s.block = 2048;
        s.blocks = u32at(&b, 32848).into();
        let date = &b[33581..33597];
        if date.iter().all(u8::is_ascii_digit) && date.iter().any(|&c| c != b'0') {
            let mut groups = vec![&date[..4]];
            groups.extend(date[4..].chunks(2));
            s.uuid = String::from_utf8(groups.join(&b'-')).unwrap();
        }
        out.push(s)
    }
    let blocks = size / 4096;
    if blocks >= 20 {
        for block in (16..20).chain(blocks - 4..blocks) {
            let offset = block * 4096;
            let mut sb = [0; 264];
            f.seek(SeekFrom::Start(offset))?;
            f.read_exact(&mut sb)?;
            if &sb[..8] == b"BREENFSS" && !out.iter().any(|s| s.offset == offset) {
                let mut s = signature("breenfs", offset, &sb[..8]);
                s.label = label(&sb[200..]);
                s.uuid = uuid(&sb[16..], false);
                s.block = 4096;
                out.push(s);
            }
        }
    }
    for sector in [512, 4096] {
        if size < sector * 3 {
            continue;
        }
        for offset in [sector, size - sector] {
            let mut header = [0; 92];
            f.seek(SeekFrom::Start(offset))?;
            f.read_exact(&mut header)?;
            if &header[..8] == b"EFI PART" {
                let mut s = signature("gpt", offset, &header[..8]);
                s.uuid = uuid(&header[56..], true);
                out.push(s)
            }
        }
    }
    if b[510..512] == [85, 170]
        && !out.iter().any(|s| s.kind == "vfat")
        && (0..4).all(|i| matches!(b[446 + 16 * i], 0 | 128))
    {
        let protected = (0..4).any(|i| b[450 + 16 * i] == 0xee);
        let mut s = signature(if protected { "PMBR" } else { "dos" }, 510, &b[510..512]);
        let id = u32at(&b, 440);
        if id != 0 {
            s.uuid = format!("{id:08x}")
        }
        out.push(s)
    }
    Ok(out)
}
pub fn erase(f: &mut (impl Read + Write + Seek), s: &Signature) -> io::Result<()> {
    f.seek(SeekFrom::Start(s.offset))?;
    let mut old = vec![0; s.bytes.len()];
    f.read_exact(&mut old)?;
    if old != s.bytes {
        return Err(io::Error::other("signature changed"));
    }
    f.seek(SeekFrom::Start(s.offset))?;
    f.write_all(&vec![0; old.len()])
}
