//! POSIX pax, cpio interchange format (odc). cpio(5), Old Binary,
//! New ASCII, and CRC formats. GNU cpio manual, Copy-out mode.
//! See the four fixed-metadata suite goldens for case, field padding,
//! inode numbering, the trailer link count, and block padding.
use super::*;

const END: &[u8] = b"TRAILER!!!";
const MAGIC: u16 = 0o70707;

#[cfg(all(test, not(target_os = "breenix")))]
#[test]
fn archive_device() {
    use std::os::unix::fs::MetadataExt;
    let raw = std::fs::metadata("/dev/null").unwrap().rdev();
    #[cfg(target_os = "linux")]
    let expected = (1, 3); // null(4)
    #[cfg(not(target_os = "linux"))]
    let expected = (bu_sys::device::major(raw), bu_sys::device::minor(raw));
    assert_eq!(parts(raw), expected);
    assert_eq!(dev(expected.0, expected.1), raw);
}

#[cfg(any(target_os = "macos", target_os = "freebsd"))]
pub use bu_sys::device::encode as dev;
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
pub fn parts(dev: u64) -> (u64, u64) {
    (bu_sys::device::major(dev), bu_sys::device::minor(dev))
}

// Breenix device encoding, shared with mknod. On Linux, archive_device
// compares the native stat(2) value with null(4).
#[cfg(any(target_os = "breenix", target_os = "linux"))]
pub fn dev(major: u64, minor: u64) -> u64 {
    major << 8 | minor & 255 | (minor & !255) << 12
}
#[cfg(any(target_os = "breenix", target_os = "linux"))]
pub fn parts(dev: u64) -> (u64, u64) {
    ((dev >> 8) & 4095, dev & 255 | ((dev >> 12) & !255))
}

pub fn sum(mut r: impl Read) -> Result<u32> {
    let mut sum = 0u32;
    let mut buf = [0; 16384];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            return Ok(sum);
        }
        sum = add(sum, &buf[..n]);
    }
}
pub fn add(sum: u32, data: &[u8]) -> u32 {
    data.iter().fold(sum, |s, &b| s.wrapping_add(b as u32))
}

pub fn next(r: &mut impl Read, format: &mut Option<Format>) -> Result<Option<Entry>> {
    use Format::*;
    let mut h = [0; 110];
    r.read_exact(&mut h[..6])?;
    let f = match &h[..6] {
        b"070701" => Newc,
        b"070702" => Crc,
        b"070707" => Odc,
        _ if h[..2] == MAGIC.to_le_bytes() || h[..2] == MAGIC.to_be_bytes() => Bin,
        _ => return Err(bad("invalid cpio magic")),
    };
    if format.is_some_and(|old| old != f) {
        return Err(bad("cpio format mismatch"));
    }
    *format = Some(f);
    let len = match f {
        Bin => 26,
        Odc => 76,
        _ => 110,
    };
    r.read_exact(&mut h[6..len])?;
    let mut e = Entry::default();
    let namesize;
    if matches!(f, Newc | Crc) {
        let mut a = [0u64; 13];
        for (v, field) in a.iter_mut().zip(h[6..].chunks_exact(8)) {
            *v = digits(field, 16)?
        }
        #[cfg(target_os = "breenix")]
        {
            e.id = (dev(a[7], a[8]), a[0]);
        }
        #[cfg(not(target_os = "breenix"))]
        {
            // The two newc device fields identify hard links within the
            // archive. Neither field is limited to the reader's dev_t.
            e.id = ((a[7] << 32) | a[8], a[0]);
        }
        e.mode = number(a[1])?;
        e.uid = number(a[2])?;
        e.gid = number(a[3])?;
        e.nlink = a[4];
        e.mtime.0 = a[5] as i64;
        e.size = a[6];
        e.rdev = dev(a[9], a[10]);
        namesize = a[11];
        if f == Crc && e.kind() == FILE {
            e.check = Some(a[12] as u32)
        }
    } else {
        let mut a = [0u64; 10];
        if f == Bin {
            let little = h[..2] == MAGIC.to_le_bytes();
            let word = |i: usize| {
                let pair = [h[2 * i], h[2 * i + 1]];
                u64::from(if little {
                    u16::from_le_bytes(pair)
                } else {
                    u16::from_be_bytes(pair)
                })
            };
            for (i, v) in a[..7].iter_mut().enumerate() {
                *v = word(i + 1)
            }
            a[7] = word(8) << 16 | word(9);
            a[8] = word(10);
            a[9] = word(11) << 16 | word(12);
        } else {
            let mut pos = 6;
            for (i, v) in a.iter_mut().enumerate() {
                let n = if i == 7 || i == 9 { 11 } else { 6 };
                *v = digits(&h[pos..pos + n], 8)?;
                pos += n
            }
        }
        e.id = (a[0], a[1]);
        e.mode = number(a[2])?;
        e.uid = number(a[3])?;
        e.gid = number(a[4])?;
        e.nlink = a[5];
        e.rdev = a[6];
        e.mtime.0 = a[7] as i64;
        namesize = a[8];
        e.size = a[9];
    }
    e.name = bytes(r, namesize, PATH_LIMIT + 1)?;
    if e.name.pop() != Some(0) {
        return Err(bad("unterminated cpio name"));
    }
    skip(r, pad(len as u64 + namesize, f.align()))?;
    if e.name == END {
        if e.size != 0 {
            return Err(bad("invalid cpio trailer"));
        }
        return Ok(None);
    }
    if e.kind() == SYM {
        e.link = bytes(r, e.size, PATH_LIMIT)?;
        skip(r, pad(e.size, f.align()))?;
        e.size = 0;
    }
    e.stored = e.size;
    Ok(Some(e))
}

pub fn header(w: &mut impl Write, f: Format, e: &Entry) -> Result<()> {
    use Format::*;
    let n = e.name.len() as u64 + 1;
    let size = if e.kind() == SYM {
        e.link.len() as u64
    } else {
        e.stored
    };
    let (devno, ino) = e.id;
    let fields = [
        devno,
        ino,
        e.mode as u64,
        e.uid as u64,
        e.gid as u64,
        e.nlink,
        e.rdev,
    ];
    let time = u64::try_from(e.mtime.0).map_err(|_| bad("negative cpio time"))?;
    let mut h = Vec::new();
    match f {
        Newc | Crc => {
            h.extend_from_slice(if f == Crc { b"070702" } else { b"070701" });
            let (dm, dn) = parts(devno);
            let (rm, rn) = parts(e.rdev);
            for v in [
                ino,
                e.mode as u64,
                e.uid as u64,
                e.gid as u64,
                e.nlink,
                time,
                size,
                dm,
                dn,
                rm,
                rn,
                n,
                e.check.unwrap_or(0) as u64,
            ] {
                write!(h, "{:08X}", number::<u32>(v)?)?;
            }
        }
        Odc => {
            write!(h, "070707")?;
            for v in fields {
                write!(h, "{v:06o}")?
            }
            write!(h, "{time:011o}{n:06o}{size:011o}")?;
            if h.len() != 76 {
                return Err(bad("odc header overflow"));
            }
        }
        Bin => {
            h.extend_from_slice(&MAGIC.to_le_bytes());
            for v in fields {
                h.extend_from_slice(&number::<u16>(v)?.to_le_bytes())
            }
            for v in [time >> 16, time & 65535, n, size >> 16, size & 65535] {
                h.extend_from_slice(&number::<u16>(v)?.to_le_bytes())
            }
        }
        _ => return Err(bad("unsupported cpio format")),
    }
    w.write_all(&h)?;
    w.write_all(&e.name)?;
    w.write_all(&[0])?;
    zeros(w, pad(h.len() as u64 + n, f.align()))?;
    if e.kind() == SYM {
        w.write_all(&e.link)?;
        zeros(w, pad(size, f.align()))?
    }
    Ok(())
}
pub fn finish(w: &mut impl Write, f: Format) -> Result<()> {
    header(
        w,
        f,
        &Entry {
            name: END.to_vec(),
            nlink: 1,
            ..Entry::default()
        },
    )
}
pub fn blocks(n: u64) {
    let count = n.div_ceil(512);
    let _ = writeln!(
        io::stderr(),
        "{count} block{}",
        if count == 1 { "" } else { "s" }
    );
}
