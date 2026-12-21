//! E2UNDO02 interoperability with the debugfs -z capture in the e2undo
//! fixture. Validate the complete record set before changing the image.
use super::*;
use std::collections::BTreeMap;
pub(super) type Changes = BTreeMap<usize, Vec<u8>>;
const KEY_MAGIC: usize = 0xcade_cade;

fn crc(data: &[u8]) -> usize {
    let mut c = u32::MAX;
    for &v in data {
        c ^= u32::from(v);
        for _ in 0..8 {
            c = (c >> 1) ^ ((c & 1).wrapping_neg() & 0x82f63b78);
        }
    }
    c as usize
}
fn wide(b: &[u8], i: usize) -> usize {
    long(b, i) | (long(b, i + 4) << 32)
}
fn invert(sb: &mut [u8]) {
    sb[56] ^= 255;
    sb[57] ^= 255;
}

pub(super) fn save(
    path: &OsStr,
    f: &mut File,
    size: usize,
    changes: &Changes,
    after: &[u8],
) -> Result<()> {
    // A single key block suffices for the offline edits we generate.
    if changes.len() >= size / 16 || changes.values().any(|v| v.len() != size) {
        return Err(bad());
    }
    let mut hdr = vec![0; size];
    hdr[..8].copy_from_slice(b"E2UNDO02");
    for (off, v) in [
        (8, changes.len()),
        (16, 1),
        (24, 2),
        (32, size),
        (36, size),
        (40, crc(after)),
        (44, 1),
    ] {
        put32(&mut hdr, off, v)
    }
    let checksum = crc(&hdr[..508]);
    put32(&mut hdr, 508, checksum);
    let mut copy = after.to_vec();
    invert(&mut copy);
    let mut keys = vec![0; size];
    put32(&mut keys, 0, KEY_MAGIC);
    let mut log = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    write(&mut log, size, &copy)?;
    for (i, &block) in changes.keys().enumerate() {
        let data = read(f, block * size, size)?;
        let at = (i + 1) * 16;
        put32(&mut keys, at, block);
        put32(&mut keys, at + 8, crc(&data));
        put32(&mut keys, at + 12, size);
        write(&mut log, (i + 3) * size, &data)?;
    }
    let checksum = crc(&keys);
    put32(&mut keys, 4, checksum);
    write(&mut log, size * 2, &keys)?;
    write(&mut log, 0, &hdr)?;
    log.sync_all()
}

pub(super) fn replay(p: &Parsed<'_>, out: &mut impl Write) -> Result<()> {
    let [log, path] = p.operands.as_slice() else {
        return Err(Error::other("expected undo log and image"));
    };
    let mut log = File::open(log)?;
    let mut image = bu_probe::image(Path::new(path), !flag(p, "n"))?;
    let offset = value(p, "o").map(number).transpose()?.unwrap_or(0);
    let hdr = read(&mut log, 0, 512)?;
    let size = long(&hdr, 32);
    let count = wide(&hdr, 8);
    if &hdr[..8] != b"E2UNDO02"
        || crc(&hdr[..508]) != long(&hdr, 508)
        || !matches!(size, 1024 | 2048 | 4096)
        || long(&hdr, 36) != size
        || wide(&hdr, 16) != 1
        || wide(&hdr, 24) != 2
        || long(&hdr, 44) != 1
        || long(&hdr, 48) != 0
        || long(&hdr, 52) != 0
        || long(&hdr, 56) != 0
        || count > 65536
    {
        return Err(bad());
    }
    let mut expected = read(&mut log, size, 1024)?;
    invert(&mut expected);
    let limit = (image.metadata()?.len() as usize)
        .checked_sub(offset)
        .ok_or_else(bad)?;
    if limit < 2048 || crc(&expected) != long(&hdr, 40) || word(&expected, 56) != 0xef53 {
        return Err(bad());
    }
    if !flag(p, "f") && read(&mut image, offset + 1024, 1024)? != expected {
        return Err(Error::other("filesystem does not match the undo log"));
    }
    let mut records = BTreeMap::new();
    let mut pos = 2;
    let mut remaining = count;
    let mut total = 0;
    while remaining > 0 {
        let mut keys = read(&mut log, pos * size, size)?;
        pos += 1;
        let checksum = long(&keys, 4);
        put32(&mut keys, 4, 0);
        if crc(&keys) != checksum || long(&keys, 0) != KEY_MAGIC {
            return Err(bad());
        }
        for key in keys[16..].chunks_exact(16).take(remaining) {
            let block = wide(key, 0);
            let n = long(key, 12);
            total += n;
            if block >= limit / size
                || n == 0
                || n % size != 0
                || n > limit - block * size
                || total > 64 << 20
            {
                return Err(bad());
            }
            let data = read(&mut log, pos * size, n)?;
            if crc(&data) != long(key, 8) || records.insert(block, (pos, data)).is_some() {
                return Err(bad());
            }
            pos += n / size;
            remaining -= 1;
        }
    }
    let mut end = 0;
    let mut changes = Changes::new();
    for (&block, (source, data)) in &records {
        if block < end {
            return Err(bad());
        }
        end = block + data.len() / size;
        if flag(p, "v") {
            writeln!(
                out,
                "Replayed block of size {} from {} to {}",
                data.len(),
                source,
                block
            )?;
        }
        if value(p, "z").is_some() {
            for (i, chunk) in data.chunks_exact(size).enumerate() {
                changes.insert(block + i, chunk.to_vec());
            }
        }
    }
    if flag(p, "n") {
        return Ok(());
    }
    if let Some(path) = value(p, "z") {
        if offset != 0 {
            return Err(bad());
        }
        let at = 1024 % size;
        let after = match changes.get(&(1024 / size)) {
            Some(b) => b[at..at + 1024].to_vec(),
            None => read(&mut image, 1024, 1024)?,
        };
        save(path, &mut image, size, &changes, &after)?;
    }
    for (block, (_, data)) in records {
        write(&mut image, offset + block * size, &data)?
    }
    image.sync_all()
}
