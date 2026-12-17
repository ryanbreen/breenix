//! POSIX pax and GNU tar Tar Internals. The gnu, ustar, pax, and
//! v7 reference captures fix octal termination, checksum, and padding.
use super::*;
fn put(dest: &mut [u8], v: &[u8]) {
    let n = dest.len().min(v.len());
    dest[..n].copy_from_slice(&v[..n])
}
fn num(dest: &mut [u8], v: i64, gnu: bool) -> Result<()> {
    let width = dest.len() - 1;
    if v >= 0 && v < (1i64 << (3 * width)) {
        put(dest, format!("{v:0width$o}").as_bytes())
    } else if gnu {
        let b = (v as i128).to_be_bytes();
        dest.copy_from_slice(&b[16 - dest.len()..]);
        dest[0] |= 128
    } else {
        return Err(bad("value exceeds tar format"));
    }
    Ok(())
}
fn emit(w: &mut impl Write, h: &mut Block) -> Result<()> {
    let sum = checksum(h);
    put(&mut h[148..156], format!("{sum:06o}\0 ").as_bytes());
    w.write_all(h)
}
// GNU Volume Header. The label-gnu capture has no mode, IDs, or magic.
pub(super) fn volume(w: &mut impl Write, name: &[u8], now: i64) -> Result<()> {
    let mut h = [0; 512];
    put(&mut h[..100], name);
    num(&mut h[136..148], now, false)?;
    h[156] = b'V';
    emit(w, &mut h)
}

pub(super) fn prefix(
    w: &mut impl Write,
    name: &[u8],
    flag: u8,
    data: &[u8],
    mtime: i64,
) -> Result<()> {
    let mut h = [0; 512];
    put(&mut h[..100], name);
    num(&mut h[100..108], 0o644, false)?;
    num(&mut h[108..116], 0, false)?;
    num(&mut h[116..124], 0, false)?;
    num(&mut h[124..136], data.len() as i64, false)?;
    if data.len() + 512 > EXT_LIMIT {
        return Err(bad("excess tar metadata"));
    }
    let stamp = if (0..1 << 33).contains(&mtime) {
        mtime
    } else {
        0
    };
    num(&mut h[136..148], stamp, false)?;
    h[156] = flag;
    put(
        &mut h[257..265],
        if matches!(flag, b'x' | b'g') {
            b"ustar\x0000"
        } else {
            b"ustar  \0"
        },
    );
    emit(w, &mut h)?;
    w.write_all(data)?;
    zeros(w, pad(data.len() as u64, 512))
}
pub(super) fn record(p: &mut Vec<u8>, key: &str, value: &[u8]) -> Result<()> {
    raw_record(p, key.as_bytes(), value)
}
pub(super) fn raw_record(p: &mut Vec<u8>, key: &[u8], value: &[u8]) -> Result<()> {
    // The decimal length includes its own digits, the space, '=', and LF.
    let base = key.len() + value.len() + 3;
    let mut n = base + 1;
    while n != base + n.to_string().len() {
        n = base + n.to_string().len()
    }
    if p.len() + n > EXT_LIMIT {
        return Err(bad("excess tar metadata"));
    }
    write!(p, "{n} ")?;
    p.extend_from_slice(key);
    p.push(b'=');
    p.extend_from_slice(value);
    p.push(b'\n');
    Ok(())
}
fn map_rows(buf: &mut [u8], items: &[(u64, u64)]) -> Result<()> {
    for (row, &(off, len)) in buf.chunks_exact_mut(24).zip(items) {
        num(&mut row[..12], number(off)?, true)?;
        num(&mut row[12..], number(len)?, true)?
    }
    Ok(())
}
pub fn header(
    w: &mut impl Write,
    f: Format,
    e: &Entry,
    settings: &metadata::Settings,
) -> Result<()> {
    let mut h = [0; 512];
    let gnu = f == Format::Gnu;
    let pax = f == Format::Pax;
    let mut p = vec![];
    let mut map = vec![];
    let sparse_name;
    let mut name = &e.name[..];
    let rules = &settings.pax;
    let mut size = e.stored;
    let mut flag = match e.kind() {
        FILE if e.hard => b'1',
        FILE if f == Format::V7 => 0,
        FILE => b'0',
        SYM => b'2',
        DIR if f == Format::V7 => 0,
        DIR => b'5',
        CHAR => b'3',
        BLOCK => b'4',
        FIFO => b'6',
        _ => return Err(bad("unsupported tar file type")),
    };
    // GNU tar manual, Tar Internals. In old GNU headers the access
    // and change times occupy the first two fields of the prefix area.
    if gnu {
        if let Some([atime, ctime]) = e.times {
            num(&mut h[345..357], atime.0, true)?;
            num(&mut h[357..369], ctime.0, true)?;
        }
    }
    if let Some(data) = &e.dumpdir {
        if gnu {
            flag = b'D';
            size = data.len() as u64;
        } else if pax {
            record(&mut p, "GNU.dumpdir", data)?;
        }
    }
    if let Some(spans) = &e.spans {
        if gnu {
            flag = b'S';
            map_rows(&mut h[386..482], spans)?;
            h[482] = u8::from(spans.len() > 4);
            num(&mut h[483..495], number(e.size)?, true)?
        } else if pax {
            settings.version.encode(&mut p, &mut map, e, spans)?;
            size += map.len() as u64;
            if settings.version != sparse::Version::Zero {
                sparse_name = keywords::expand(b"%d/GNUSparseFile.%p/%f", &e.name)?;
                name = &sparse_name;
            }
        }
    }
    for (v, kind, key) in [(&e.link[..], b'K', "linkpath"), (name, b'L', "path")] {
        if v.len() <= 100
            || (kind == b'L'
                && pax
                && e.spans.is_some()
                && settings.version != sparse::Version::Zero)
        {
            continue;
        }
        if gnu {
            prefix(w, b"././@LongLink", kind, &[v, b"\0"].concat(), 0)?
        } else if pax {
            if !rules.deleted(key.as_bytes()) {
                record(&mut p, key, v)?;
            }
        } else if f == Format::Ustar && kind == b'L' {
            let pos = (0..name.len().min(156))
                .rev()
                .find(|&i| name[i] == b'/' && i + 1 < name.len() && name.len() - i <= 101)
                .ok_or_else(|| bad("name too long for ustar"))?;
            put(&mut h[345..500], &name[..pos]);
            name = &name[pos + 1..]
        } else {
            return Err(bad("name too long for tar format"));
        }
    }
    put(&mut h[..100], name);
    put(&mut h[157..257], &e.link);
    h[156] = flag;
    num(&mut h[100..108], i64::from(e.mode & 0o7777), gnu)?;
    for (pos, width, key, v) in [
        (108, 8, "uid", i64::from(e.uid)),
        (116, 8, "gid", i64::from(e.gid)),
        (124, 12, "size", number(size)?),
        (136, 12, "mtime", e.mtime.0),
    ] {
        let dest = &mut h[pos..pos + width];
        if pax && (v < 0 || v >= 1i64 << (3 * (width - 1)) || (key == "mtime" && e.mtime.1 != 0)) {
            if !rules.deleted(key.as_bytes()) {
                let text = if key == "mtime" {
                    keywords::time(e.mtime)
                } else {
                    v.to_string()
                };
                record(&mut p, key, text.as_bytes())?;
            }
            let base = if (0..1i64 << (3 * (width - 1))).contains(&v) {
                v
            } else {
                0
            };
            num(dest, base, false)?
        } else {
            num(dest, v, gnu)?
        }
    }
    if f != Format::V7 {
        put(
            &mut h[257..265],
            if gnu { b"ustar  \0" } else { b"ustar\x0000" },
        );
        put(&mut h[265..297], &e.user);
        put(&mut h[297..329], &e.group);
        if matches!(e.kind(), CHAR | BLOCK) {
            let (a, b) = cpio::parts(e.rdev);
            num(&mut h[329..337], number(a)?, gnu)?;
            num(&mut h[337..345], number(b)?, gnu)?
        }
    }
    if pax {
        for (key, value) in [("uname", &e.user), ("gname", &e.group)] {
            if (value.len() >= 32 || !value.is_ascii()) && !rules.deleted(key.as_bytes()) {
                record(&mut p, key, value)?;
            }
        }
        if let Some([atime, ctime]) = e.times {
            for (key, t) in [("atime", atime), ("ctime", ctime)] {
                if !rules.deleted(key.as_bytes()) {
                    record(&mut p, key, keywords::time(t).as_bytes())?;
                }
            }
        }
        for attr in &e.xattrs {
            let key = attr.keyword();
            if !rules.deleted(&key) {
                raw_record(&mut p, &key, &attr.value)?;
            }
        }
        rules.extended(w, e, p)?;
    }
    emit(w, &mut h)?;
    if gnu {
        if let Some(data) = &e.dumpdir {
            w.write_all(data)?;
            zeros(w, pad(size, 512))?;
        }
        if let Some(spans) = &e.spans {
            let mut rest = spans.get(4..).unwrap_or_default();
            while !rest.is_empty() {
                let mut ext = [0; 512];
                map_rows(&mut ext[..504], rest)?;
                rest = rest.get(21..).unwrap_or_default();
                ext[504] = u8::from(!rest.is_empty());
                w.write_all(&ext)?
            }
        }
    }
    w.write_all(&map)
}
