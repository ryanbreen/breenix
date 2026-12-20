//! Classic ext2. Layout from the kernel.org ext2 documentation and
//! Card, Ts'o, and Tweedie, Design and Implementation of the Second
//! Extended Filesystem. Limit images to 4 GiB and 262144 inodes.
#![forbid(unsafe_code)]
mod admin;
pub use admin::admin;
use bu_uuid::Uuid;
use std::{
    fs::File,
    io::{Error, Read, Result, Seek, SeekFrom, Write},
};
fn word(b: &[u8], p: usize) -> usize {
    u16::from_le_bytes(b[p..p + 2].try_into().unwrap()) as usize
}
fn long(b: &[u8], p: usize) -> usize {
    u32::from_le_bytes(b[p..p + 4].try_into().unwrap()) as usize
}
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
fn read(f: &mut File, pos: usize, n: usize) -> Result<Vec<u8>> {
    let mut b = vec![0; n];
    f.seek(SeekFrom::Start(pos as u64))?;
    f.read_exact(&mut b)?;
    Ok(b)
}

fn bad() -> Error {
    Error::other("invalid or unsupported ext2 metadata")
}
fn bit(map: &[u8], i: usize) -> bool {
    map[i / 8] & (1 << (i % 8)) != 0
}
fn mark(map: &mut [u8], i: usize) {
    map[i / 8] |= 1 << (i % 8)
}
fn bitmap(size: usize, count: usize, used: usize) -> Vec<u8> {
    let mut b = vec![255; size];
    for i in used..count {
        b[i / 8] &= !(1 << (i % 8))
    }
    b
}
fn inode(size: usize, block: usize, time: usize, root: bool) -> [u8; 128] {
    let mut b = [0; 128];
    put(&mut b, 0, if root { 0o40755 } else { 0o40700 });
    for off in [8, 12, 16] {
        put32(&mut b, off, time)
    }
    put32(&mut b, 4, size);
    put(&mut b, 26, if root { 3 } else { 2 });
    put32(&mut b, 28, size / 512);
    put32(&mut b, 40, block);
    b
}
fn dirent(b: &mut [u8], n: usize, name: &[u8]) {
    let len = b.len();
    put32(b, 0, n);
    put(b, 4, len);
    b[6] = name.len() as u8;
    b[7] = 2;
    b[8..8 + name.len()].copy_from_slice(name);
}
fn directory(size: usize, n: usize) -> Vec<u8> {
    let mut b = vec![0; size];
    dirent(&mut b[..12], n, b".");
    if n == 2 {
        dirent(&mut b[12..24], 2, b"..");
        dirent(&mut b[24..], 11, b"lost+found")
    } else {
        dirent(&mut b[12..], 2, b"..")
    }
    b
}
pub struct Format<'a> {
    pub size: usize,
    pub blocks: usize,
    pub count: Option<usize>,
    pub percent: f64,
    pub label: &'a [u8],
    pub uuid: Uuid,
    pub time: usize,
}
pub struct Stats {
    pub blocks: usize,
    pub inodes: usize,
    pub free: usize,
    pub unused: usize,
}
const LIMIT: usize = 262144;
pub fn format(f: &mut File, opt: Format<'_>) -> Result<Stats> {
    let Format {
        size,
        mut blocks,
        count,
        percent,
        label,
        uuid,
        time,
    } = opt;
    if !matches!(size, 1024 | 2048 | 4096)
        || !(32..=(1usize << 32) / size).contains(&blocks)
        || blocks * size > f.metadata()?.len() as usize
        || !(0.0..=50.0).contains(&percent)
    {
        return Err(bad());
    }
    let first = usize::from(size == 1024);
    let per = size * 8;
    let ratio = if blocks * size < 512 << 20 {
        4096
    } else {
        16384
    };
    let want = count.unwrap_or(blocks * size / ratio).max(16);
    if want > LIMIT {
        return Err(bad());
    }
    let mut groups = (blocks - first).div_ceil(per);
    let (ipg, desc, table) = loop {
        // The first group owns the reserved inode range and lost+found.
        let ipg = want.div_ceil(groups).max(11).next_multiple_of(size / 128);
        let desc = (groups * 32).div_ceil(size);
        let table = ipg * 128 / size;
        if ipg > per || ipg * groups > LIMIT || table + 4 + desc >= per {
            return Err(bad());
        }
        if blocks - first - (groups - 1) * per >= table + 5 + desc {
            break (ipg, desc, table);
        }
        if groups == 1 {
            return Err(bad());
        }
        groups -= 1;
        blocks = first + groups * per;
    };
    let meta = 3 + desc + table;
    let inodes = ipg * groups;
    let free = blocks - first - meta * groups - 2;
    let mut sb = [0; 1024];
    let log = size.trailing_zeros() as usize - 10;
    for (pos, v) in [
        (0, inodes),
        (4, blocks),
        (8, (blocks as f64 * percent / 100.) as usize),
        (12, free),
        (16, inodes - 11),
        (20, first),
        (24, log),
        (28, log),
        (32, per),
        (36, per),
        (40, ipg),
        (48, time),
        (64, time),
        (76, 1),
        (84, 11),
        (96, 2),
    ] {
        put32(&mut sb, pos, v)
    }
    for (pos, v) in [(54, 65535), (56, 0xef53), (58, 1), (60, 1), (88, 128)] {
        put(&mut sb, pos, v)
    }
    sb[104..120].copy_from_slice(&uuid.0);
    let len = label.len().min(16);
    sb[120..120 + len].copy_from_slice(&label[..len]);
    let mut descriptors = vec![0; desc * size];
    write(f, 0, &[0; 2048])?;
    for g in 0..groups {
        let base = first + g * per;
        let n = (blocks - base).min(per);
        let bm = base + 1 + desc;
        let used = if g == 0 { 11 } else { 0 };
        let dirs = if g == 0 { 2 } else { 0 };
        let d = &mut descriptors[32 * g..];
        for i in 0..3 {
            put32(d, i * 4, bm + i)
        }
        put(d, 12, n - meta - dirs);
        put(d, 14, ipg - used);
        put(d, 16, dirs);
        write(f, bm * size, &bitmap(size, n, meta + dirs))?;
        write(f, (bm + 1) * size, &bitmap(size, ipg, used))?;
        let start = (bm + 2) * size;
        let zeros = vec![0; size];
        for i in 0..table {
            write(f, start + i * size, &zeros)?
        }
        if g == 0 {
            for (num, block) in [(2, base + meta), (11, base + meta + 1)] {
                write(
                    f,
                    start + (num - 1) * 128,
                    &inode(size, block, time, num == 2),
                )?;
                write(f, block * size, &directory(size, num))?;
            }
        }
    }
    for g in (0..groups).rev() {
        let base = first + g * per;
        put(&mut sb, 90, g);
        write(f, (base + 1) * size, &descriptors)?;
        write(f, if g == 0 { 1024 } else { base * size }, &sb)?;
    }
    f.sync_all()?;
    Ok(Stats {
        blocks,
        inodes,
        free,
        unused: inodes - 11,
    })
}

mod check;
pub use check::{check, Mode, Report};
