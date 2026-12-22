//! Version 3 process accounting records, as acct(5) lays them out and as
//! acct(2) writes them (Breenix K55): 64 bytes each, in the byte order the
//! version byte names, with times in AHZ ticks packed as comp_t.
#![forbid(unsafe_code)]
use std::{
    ffi::OsStr,
    fs,
    io::{self, Read},
    os::unix::{ffi::OsStrExt, ffi::OsStringExt, fs::FileTypeExt, fs::MetadataExt},
    path::Path,
};

/// The size of one record.
pub const RECORD: usize = 64;
/// Ticks per second in version 3 records.
pub const AHZ: f64 = 100.0;
/// Where the readers look when no file is named.
pub const DEFAULT_FILE: &str = "/var/log/account/pacct";

pub const AFORK: u8 = 0x01;
pub const ASU: u8 = 0x02;
pub const ACOMPAT: u8 = 0x04;
pub const ACORE: u8 = 0x08;
pub const AXSIG: u8 = 0x10;
/// acct(5): the version byte's ACCT_BYTEORDER bit, set in records written
/// big-endian. The reference's --byteswap output, recorded in the
/// dump-acct suite, sets it on records it writes big-endian.
pub const BYTEORDER: u8 = 0x80;

/// The flag letters, in the order the readers print them.
const LETTERS: [(u8, u8); 5] = [(ASU, b'S'), (AFORK, b'F'), (ACOMPAT, b'C'), (ACORE, b'D'), (AXSIG, b'X')];

/// One record, its comp_t fields expanded.
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub flag: u8,
    pub version: u8,
    pub tty: u16,
    pub exitcode: u32,
    pub uid: u32,
    pub gid: u32,
    pub pid: u32,
    pub ppid: u32,
    pub btime: u32,
    pub etime: f32,
    pub utime: u64,
    pub stime: u64,
    pub mem: u64,
    pub io: u64,
    pub rw: u64,
    pub minflt: u64,
    pub majflt: u64,
    pub swaps: u64,
    /// The command name, up to its first NUL.
    pub comm: Vec<u8>,
    /// The record as stored.
    pub raw: [u8; RECORD],
}

/// comp_t: a 13-bit mantissa and a 3-bit base-8 exponent.
pub fn comp_t(c: u16) -> u64 {
    u64::from(c & 0x1fff) << (u32::from(c >> 13) * 3)
}

impl Record {
    /// Decode a record in the byte order its version byte names: acct(5)'s
    /// ACCT_BYTEORDER bit (0x80) marks a big-endian record, and without it
    /// the fields are little-endian. `version` drops that bit; `raw` keeps
    /// the bytes as stored.
    pub fn parse(raw: &[u8; RECORD]) -> Record {
        let big = raw[1] & BYTEORDER != 0;
        let u16_at = |at: usize| {
            let b = [raw[at], raw[at + 1]];
            if big {
                u16::from_be_bytes(b)
            } else {
                u16::from_le_bytes(b)
            }
        };
        let u32_at = |at: usize| {
            let b = [raw[at], raw[at + 1], raw[at + 2], raw[at + 3]];
            if big {
                u32::from_be_bytes(b)
            } else {
                u32::from_le_bytes(b)
            }
        };
        let comm = &raw[48..64];
        let end = comm.iter().position(|&b| b == 0).unwrap_or(comm.len());
        Record {
            flag: raw[0],
            version: raw[1] & !BYTEORDER,
            tty: u16_at(2),
            exitcode: u32_at(4),
            uid: u32_at(8),
            gid: u32_at(12),
            pid: u32_at(16),
            ppid: u32_at(20),
            btime: u32_at(24),
            etime: f32::from_bits(u32_at(28)),
            utime: comp_t(u16_at(32)),
            stime: comp_t(u16_at(34)),
            mem: comp_t(u16_at(36)),
            io: comp_t(u16_at(38)),
            rw: comp_t(u16_at(40)),
            minflt: comp_t(u16_at(42)),
            majflt: comp_t(u16_at(44)),
            swaps: comp_t(u16_at(46)),
            comm: comm[..end].to_vec(),
            raw: *raw,
        }
    }

    /// The five flag columns, `SFCDX`, a space for each flag not set.
    pub fn flags(&self) -> String {
        LETTERS
            .iter()
            .map(|&(bit, letter)| if self.flag & bit != 0 { letter as char } else { ' ' })
            .collect()
    }

    pub fn forked(&self) -> bool {
        self.flag & AFORK != 0
    }

    /// The record in the host's byte order, as the reference's raw copies
    /// write each record whatever order it was read in.
    pub fn native(&self) -> [u8; RECORD] {
        if self.stored_natively() {
            self.raw
        } else {
            self.byteswapped()
        }
    }

    /// The record in the byte order the host does not use, for --byteswap.
    pub fn foreign(&self) -> [u8; RECORD] {
        if self.stored_natively() {
            self.byteswapped()
        } else {
            self.raw
        }
    }

    fn stored_natively(&self) -> bool {
        (self.raw[1] & BYTEORDER != 0) == cfg!(target_endian = "big")
    }

    /// User plus system time in seconds.
    pub fn cpu_seconds(&self) -> f64 {
        (self.utime + self.stime) as f64 / AHZ
    }

    /// The record with each multi-byte field's bytes reversed, for files
    /// written in the other byte order.
    pub fn byteswapped(&self) -> [u8; RECORD] {
        let mut out = self.raw;
        out[1] ^= BYTEORDER;
        for (at, len) in [(2, 2), (4, 4), (8, 4), (12, 4), (16, 4), (20, 4), (24, 4), (28, 4)] {
            out[at..at + len].reverse();
        }
        for at in (32..48).step_by(2) {
            out.swap(at, at + 1);
        }
        out
    }
}

/// Whole records from `data`; a trailing partial record is dropped and
/// reported by the second value.
pub fn records(data: &[u8]) -> (Vec<Record>, bool) {
    let chunks = data.chunks_exact(RECORD);
    let partial = !chunks.remainder().is_empty();
    let records = chunks
        .map(|chunk| Record::parse(chunk.try_into().expect("chunks_exact yields whole records")))
        .collect();
    (records, partial)
}

/// Read a whole accounting file, `-` meaning standard input.
pub fn read_file(path: &OsStr) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    if path == "-" {
        io::stdin().lock().read_to_end(&mut data)?;
    } else {
        fs::File::open(path)?.read_to_end(&mut data)?;
    }
    Ok(data)
}

/// The readers' message for a file they cannot open.
pub fn open_message(path: &OsStr, error: &io::Error) -> String {
    format!("couldn't open file '{}': {}", path.to_string_lossy(), bu_diag::file_error(error))
}

/// `true` for the bytes the readers print as themselves.
pub fn printable(b: u8) -> bool {
    (0x20..0x7f).contains(&b)
}

/// The command name with each unprintable byte shown as `?`.
pub fn shown_name(comm: &[u8]) -> Vec<u8> {
    comm.iter().map(|&b| if printable(b) { b } else { b'?' }).collect()
}

/// Left-justify `bytes` in `width` columns, as `%-Ns` does.
pub fn pad(bytes: &[u8], width: usize) -> Vec<u8> {
    let mut out = bytes.to_vec();
    out.resize(width.max(bytes.len()), b' ');
    out
}

/// Names terminals from the 16-bit ac_tty: `__` for none, `pts/N` for the
/// pseudo-terminal majors, a /dev name when one has that number, and
/// `[major,minor]` otherwise.
pub struct Terminals {
    devices: Option<Vec<(u64, u64, Vec<u8>)>>,
}

impl Default for Terminals {
    fn default() -> Self {
        Self::new()
    }
}

impl Terminals {
    pub fn new() -> Self {
        Self { devices: None }
    }

    /// A namer that never looks in /dev, for tests.
    pub fn without_dev() -> Self {
        Self { devices: Some(Vec::new()) }
    }

    pub fn name(&mut self, tty: u16) -> Vec<u8> {
        if tty == 0 {
            return b"__".to_vec();
        }
        let (major, minor) = (u64::from(tty >> 8), u64::from(tty & 0xff));
        if (136..144).contains(&major) {
            return format!("pts/{}", (major - 136) * 256 + minor).into_bytes();
        }
        let devices = self.devices.get_or_insert_with(|| scan(Path::new("/dev")));
        match devices.iter().find(|(a, b, _)| (*a, *b) == (major, minor)) {
            Some((_, _, name)) => name.clone(),
            None => format!("[{major},{minor}]").into_bytes(),
        }
    }
}

/// The character devices directly in `dir`, following symbolic links.
fn scan(dir: &Path) -> Vec<(u64, u64, Vec<u8>)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let meta = fs::metadata(entry.path()).ok()?;
            meta.file_type().is_char_device().then(|| {
                let (major, minor) = split(meta.rdev());
                (major, minor, entry.file_name().as_bytes().to_vec())
            })
        })
        .collect()
}

#[cfg(any(target_os = "macos", target_os = "freebsd"))]
fn split(dev: u64) -> (u64, u64) {
    (bu_sys::device::major(dev), bu_sys::device::minor(dev))
}

#[cfg(not(any(target_os = "macos", target_os = "freebsd")))]
fn split(dev: u64) -> (u64, u64) {
    (((dev >> 8) & 0xfff) | ((dev >> 32) & 0xffff_f000), (dev & 0xff) | ((dev >> 12) & 0xffff_ff00))
}

/// ctime(3)'s layout without its newline: `Tue Nov 14 22:13:20 2023`.
pub struct Clock {
    zone: bu_time::Zone,
}

impl Default for Clock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock {
    /// The zone TZ names, or localtime.
    pub fn new() -> Self {
        let tz = std::env::var("TZ").ok();
        Self { zone: bu_time::Zone::load(tz.as_deref()).unwrap_or_else(|_| bu_time::Zone::utc()) }
    }

    pub fn utc() -> Self {
        Self { zone: bu_time::Zone::utc() }
    }

    pub fn ctime(&self, seconds: u32) -> String {
        bu_time::Timestamp::new(i64::from(seconds), 0)
            .ok()
            .and_then(|t| self.zone.format(t, "%a %b %e %H:%M:%S %Y").ok())
            .unwrap_or_default()
    }
}

/// A user's name, or the number when the account database has none.
pub fn user_name(uid: u32) -> Vec<u8> {
    bu_sys::owner_name(uid).map_or_else(|| uid.to_string().into_bytes(), |n| n.into_vec())
}

/// A group's name, or the number.
pub fn group_name(gid: u32) -> Vec<u8> {
    bu_sys::group_name(gid).map_or_else(|| gid.to_string().into_bytes(), |n| n.into_vec())
}

/// atoi(3): optional blanks and sign, then leading digits; anything else is 0.
pub fn atoi(s: &OsStr) -> i64 {
    let bytes = s.as_bytes();
    let mut i = bytes.iter().take_while(|b| b.is_ascii_whitespace()).count();
    let negative = match bytes.get(i) {
        Some(b'-') => {
            i += 1;
            true
        }
        Some(b'+') => {
            i += 1;
            false
        }
        _ => false,
    };
    let mut n: i64 = 0;
    for &b in bytes[i..].iter().take_while(|b| b.is_ascii_digit()) {
        n = n.saturating_mul(10).saturating_add(i64::from(b - b'0'));
    }
    if negative {
        -n
    } else {
        n
    }
}


#[cfg(test)]
mod tests;
