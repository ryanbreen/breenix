//! FAT12, FAT16, and FAT32, Microsoft FAT specification sections 3–7.
use super::*;
use bu_opt::{Arg, Spec};
use std::{
    env,
    ffi::{OsStr, OsString},
    io::{self, Read},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::ExitCode,
    time::{SystemTime, UNIX_EPOCH},
};
mod check;

fn bad() -> Error {
    Error::other("invalid or unsupported FAT metadata")
}
/// A failure the reference reports with this exact line and exit status.
#[derive(Debug)]
struct Fail(u8, String);
impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.1)
    }
}
impl std::error::Error for Fail {}
fn fail(status: u8, line: impl Into<String>) -> Error {
    Error::other(Fail(status, line.into()))
}
/// Open the image. The reference reports one it cannot open as
/// `open: REASON` with status 6 (cases missing and missing-bytes).
fn open(path: &OsStr, write: bool) -> Result<File> {
    let opened = if write {
        bu_probe::image(Path::new(path), true)
    } else {
        File::open(path)
    };
    opened.map_err(|e| match e.raw_os_error() {
        Some(_) => fail(6, format!("open: {}", bu_diag::file_error(&e))),
        None => e,
    })
}
fn word(b: &[u8], p: usize) -> usize {
    u16::from_le_bytes([b[p], b[p + 1]]) as usize
}
fn long(b: &[u8], p: usize) -> usize {
    u32::from_le_bytes(b[p..p + 4].try_into().unwrap()) as usize
}
fn read(f: &mut File, pos: usize, len: usize) -> Result<Vec<u8>> {
    f.seek(SeekFrom::Start(pos as u64))?;
    let mut data = vec![0; len];
    f.read_exact(&mut data)?;
    Ok(data)
}
struct Disk {
    boot: Vec<u8>,
    sector: usize,
    cluster: usize,
    reserved: usize,
    copies: usize,
    total: usize,
    root_entries: usize,
    root: usize,
    data: usize,
    bits: usize,
    count: usize,
    fat: Vec<u8>,
}
impl Disk {
    fn load(f: &mut File) -> Result<Self> {
        let boot = read(f, 0, 512)?;
        let sector = word(&boot, 11);
        if sector == 0 {
            // Case zeros.
            return Err(fail(1, "Logical sector size is zero."));
        }
        let spc = boot[13] as usize;
        let reserved = word(&boot, 14);
        let copies = boot[16] as usize;
        let root_entries = word(&boot, 17);
        let total = match word(&boot, 19) {
            0 => long(&boot, 32),
            n => n,
        };
        let wide = word(&boot, 22) == 0;
        let length = if wide {
            long(&boot, 36)
        } else {
            word(&boot, 22)
        };
        if !matches!(sector, 512 | 1024 | 2048 | 4096)
            || !spc.is_power_of_two()
            || spc > 128
            || reserved == 0
            || !(1..=2).contains(&copies)
            || length == 0
            || length * sector > 64 << 20
            || wide != (root_entries == 0)
            || wide && (word(&boot, 40) & 128 != 0 || word(&boot, 42) != 0)
            || word(&boot, 510) != 0xaa55
            || !matches!(boot[0], 0xeb | 0xe9)
        {
            return Err(bad());
        }
        let root = reserved + length * copies;
        let data = root + (root_entries * 32).div_ceil(sector);
        let count = total.checked_sub(data).ok_or_else(bad)? / spc;
        let bits = if wide {
            32
        } else if count < 4085 {
            12
        } else {
            16
        };
        if count == 0 || !wide && count >= 65525 || (count + 2) * bits > length * sector * 8 {
            return Err(bad());
        }
        read(f, total * sector - 1, 1)?;
        let fat = read(f, reserved * sector, length * sector)?;
        if fat[0] != boot[21] || fat[1] != 255 {
            return Err(bad());
        }
        if copies == 2 {
            for (i, part) in fat.chunks(65536).enumerate() {
                if part != read(f, (reserved + length) * sector + i * 65536, part.len())? {
                    return Err(Error::other("FAT copies differ"));
                }
            }
        }
        Ok(Self {
            boot,
            sector,
            cluster: spc * sector,
            reserved,
            copies,
            total,
            root_entries,
            root,
            data,
            bits,
            count,
            fat,
        })
    }
    fn valid(&self, n: usize) -> bool {
        (2..self.count + 2).contains(&n)
    }
    fn offset(&self, n: usize) -> usize {
        self.data * self.sector + (n - 2) * self.cluster
    }
    fn entry(&self, n: usize) -> usize {
        match self.bits {
            12 => (word(&self.fat, n + n / 2) >> (4 * (n % 2))) & 0xfff,
            16 => word(&self.fat, n * 2),
            _ => long(&self.fat, n * 4) & 0x0fff_ffff,
        }
    }
    fn end(&self) -> usize {
        (1 << self.bits.min(28)) - 8
    }
    fn root_cluster(&self) -> usize {
        if self.bits == 32 {
            long(&self.boot, 44)
        } else {
            0
        }
    }
    fn walk(
        &self,
        first: usize,
        used: &mut [bool],
        mut visit: impl FnMut(usize) -> Result<()>,
    ) -> Result<usize> {
        let mut n = first;
        let mut len = 0;
        loop {
            if !self.valid(n) || used[n] {
                return Err(Error::other("invalid, cyclic, or shared cluster chain"));
            }
            used[n] = true;
            visit(n)?;
            len += 1;
            n = self.entry(n);
            if n >= self.end() {
                return Ok(len);
            }
            if n >= self.end() - 8 {
                return Err(bad());
            }
        }
    }
    fn directory(
        &self,
        f: &mut File,
        start: usize,
        used: &mut [bool],
        mut visit: impl FnMut(usize, &[u8]) -> Result<()>,
    ) -> Result<()> {
        // A 0x00 first byte ends the directory. Reuse that slot only if a
        // second terminator or the directory boundary follows it, so stale
        // entries remain hidden.
        let mut pending = None;
        let mut ended = false;
        let root = start == self.root_cluster();
        let mut empty = 0;
        let mut scan = |pos, len| {
            if ended {
                return Ok(());
            }
            for (i, e) in read(f, pos, len)?.chunks_exact(32).enumerate() {
                let offset = pos + i * 32;
                if let Some(previous) = pending.take() {
                    if e[0] != 0 || empty >= 10000 {
                        ended = true;
                        break;
                    }
                    visit(previous, &[0; 32])?;
                    empty += 1;
                }
                if e[0] == 0 {
                    if !root {
                        ended = true;
                        break;
                    }
                    pending = Some(offset);
                } else {
                    visit(offset, e)?;
                }
            }
            Ok(())
        };
        if start == 0 && self.bits != 32 {
            scan(self.root * self.sector, self.root_entries * 32)?;
        } else {
            self.walk(start, used, |n| scan(self.offset(n), self.cluster))?;
        }
        if let Some(last) = pending {
            visit(last, &[0; 32])?;
        }
        Ok(())
    }
}
pub fn admin(name: &str, version: &str, mut argv: impl Iterator<Item = OsString>) -> ExitCode {
    let mut out = io::stdout().lock();
    // The version line names the command as invoked (dosfsck, fsck.vfat);
    // `name` selects the tool.
    let invoked = argv.next();
    let shown = invoked
        .as_deref()
        .and_then(|arg0| Path::new(arg0).file_name())
        .and_then(OsStr::to_str)
        .unwrap_or(name);
    let line = bu_diag::version_line(shown, version);
    let args = argv.collect::<Vec<_>>();
    if args.len() == 1 && args[0] == "--version" {
        return if writeln!(out, "{line}").and_then(|_| out.flush()).is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    let check = name == "fsck.fat";
    let result = bu_sys::default_sigpipe().and_then(|_| {
        if check {
            check::run(&args, &mut out)
        } else {
            label(&line, &args, &mut out).map(|_| 0)
        }
    });
    match result.and_then(|status| {
        out.flush()?;
        Ok(status)
    }) {
        Ok(status) => ExitCode::from(status),
        Err(e) => {
            let _ = writeln!(io::stderr(), "{e}");
            if let Some(Fail(status, _)) = e.get_ref().and_then(|r| r.downcast_ref::<Fail>()) {
                ExitCode::from(*status)
            } else if check && e.kind() == io::ErrorKind::InvalidInput {
                ExitCode::from(2)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}

const HIGH:&str="ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜø£Ø×ƒáíóúñÑªº¿®¬½¼¡«»░▒▓│┤ÁÂÀ©╣║╗╝¢¥┐└┴┬├─┼ãÃ╚╔╩╦╠═╬¤ðÐÊËÈıÍÎÏ┘┌█▄¦Ì▀ÓßÔÒõÕµþÞÚÛÙýÝ¯´\u{ad}±‗¾¶§÷¸°¨·¹³²■\u{a0}";
fn encode(arg: &OsStr) -> Result<[u8; 11]> {
    let mut label = [b' '; 11];
    let mut bytes = arg.as_bytes();
    let mut i = 0;
    while !bytes.is_empty() {
        if i == 11 {
            // Case too-long; dosfslabel prints the same line.
            return Err(fail(
                1,
                "fatlabel: labels can be no longer than 11 characters",
            ));
        }
        let c = match std::str::from_utf8(bytes) {
            Ok(text) => text.chars().next(),
            Err(e) => std::str::from_utf8(&bytes[..e.valid_up_to()])
                .ok()
                .and_then(|s| s.chars().next()),
        };
        label[i] = match c {
            Some(ch) if !ch.is_ascii() => {
                128 + HIGH
                    .chars()
                    .position(|x| x == ch)
                    .ok_or_else(|| Error::other("label cannot be encoded in CP850"))?
                    as u8
            }
            _ => bytes[0],
        };
        bytes = &bytes[c.map_or(1, char::len_utf8)..];
        i += 1;
    }
    if label[0] == 0xe5
        || label
            .iter()
            .any(|c| *c < 32 || b"\"*+,./:;<=>?[\\]|".contains(c))
    {
        return Err(Error::other("invalid character in label"));
    }
    Ok(label)
}
fn stamp(entry: &mut [u8]) -> Result<()> {
    use bu_time::{Timestamp, Zone};
    let epoch = match env::var_os("SOURCE_DATE_EPOCH") {
        Some(time) => time.to_str().and_then(|s| s.parse().ok()).ok_or_else(bad)?,
        None => SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(Error::other)?
            .as_secs() as i64,
    };
    let time = Timestamp::new(epoch, 0).map_err(|_| bad())?;
    let zone = Zone::load(env::var("TZ").ok().as_deref()).unwrap_or_else(|_| Zone::utc());
    let val = |fmt| {
        zone.format(time, fmt)
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or_else(bad)
    };
    put(
        entry,
        22,
        (val("%H")? << 11) | (val("%M")? << 5) | (val("%S")? / 2),
    );
    put(
        entry,
        24,
        ((val("%Y")?.clamp(1980, 2107) - 1980) << 9) | (val("%m")? << 5) | val("%d")?,
    );
    Ok(())
}
fn label(version_line: &str, args: &[OsString], out: &mut impl Write) -> Result<()> {
    let specs = [
        Spec::new("volume-id", Some('i'), Arg::Flag),
        Spec::new("reset", Some('r'), Arg::Flag),
        Spec::new("codepage", Some('c'), Arg::Required),
        Spec::new("help", Some('h'), Arg::Flag),
        Spec::new("version", Some('V'), Arg::Flag),
    ];
    let p = bu_opt::getopt_native(&specs, args).map_err(|_| Error::other("invalid option"))?;
    let has = |name| p.options.iter().any(|o| o.name == name);
    if has("help") {
        return writeln!(out,"Usage: fatlabel [-i] [-r] [-c 850] IMAGE [VALUE]\nRead or set a FAT label, select the hexadecimal serial with -i, or reset with -r.");
    }
    if has("version") {
        return writeln!(out, "{version_line}");
    }
    if p.options
        .iter()
        .any(|o| o.value.is_some_and(|s| s != "850"))
    {
        return Err(Error::other("only code page 850 is supported"));
    }
    let reset = has("reset");
    let (path, value) = match p.operands.as_slice() {
        [path] => (*path, None),
        [path, v] if !reset => (*path, Some(*v)),
        _ => return Err(Error::other("expected an image and an optional new value")),
    };
    let modify = reset || value.is_some();
    let mut f = open(path, modify)?;
    let disk = Disk::load(&mut f)?;
    let mut boot = disk.boot.clone();
    let ext = if disk.bits == 32 { 64 } else { 36 };
    let mut change = None;
    if has("volume-id") {
        if !modify {
            return writeln!(out, "{:08x}", long(&boot, ext + 3));
        }
        if let Some(id) = value {
            let n = id
                .to_str()
                .and_then(|s| u32::from_str_radix(s.trim_start_matches("0x"), 16).ok())
                .ok_or_else(|| Error::other("invalid volume ID"))?;
            put32(&mut boot, ext + 3, n as usize);
        } else if bu_sys::random_bytes(&mut boot[ext + 3..ext + 7])? != 4 {
            return Err(Error::other("short random read"));
        }
    } else {
        let (mut slot, mut current) = (None, None);
        disk.directory(
            &mut f,
            disk.root_cluster(),
            &mut vec![false; disk.count + 2],
            |pos, e| {
                if matches!(e[0], 0 | 229) {
                    slot.get_or_insert(pos);
                } else if e[11] & 0x18 == 8
                    && e[11] != 15
                    && current.replace((pos, e.to_vec())).is_some()
                {
                    return Err(bad());
                }
                Ok(())
            },
        )?;
        if !modify {
            if let Some((_, entry)) = current {
                let end = entry[..11]
                    .iter()
                    .rposition(|&v| v != 32)
                    .map_or(0, |i| i + 1);
                for &c in &entry[..end] {
                    if c < 128 {
                        out.write_all(&[c])?
                    } else {
                        write!(
                            out,
                            "{}",
                            HIGH.chars().nth((c - 128) as usize).ok_or_else(bad)?
                        )?
                    }
                }
                writeln!(out)?
            }
            return Ok(());
        }
        let mut name = encode(value.unwrap_or_default())?;
        if name == [32; 11] || name == *b"NO NAME    " {
            name = *b"NO NAME    ";
            if let Some((pos, mut e)) = current {
                e[0] = 229;
                e[11] = 0;
                change = Some((pos, e))
            }
        } else {
            let (pos, mut entry) = match current {
                Some(pair) => pair,
                None => (
                    slot.ok_or_else(|| Error::other("root directory full"))?,
                    vec![0; 32],
                ),
            };
            if name.iter().any(u8::is_ascii_lowercase) {
                writeln!(
                    io::stderr(),
                    "fatlabel: Warning: lowercase labels might not work properly on some systems"
                )?
            }
            entry[..11].copy_from_slice(&name);
            entry[11] = 8;
            stamp(&mut entry)?;
            change = Some((pos, entry))
        }
        boot[ext + 7..ext + 18].copy_from_slice(&name);
    }
    if boot[ext + 2] != 0x29 {
        return Err(bad());
    }
    if disk.bits == 32 {
        let backup = word(&boot, 50);
        if !matches!(backup, 0 | 65535) {
            if backup >= disk.reserved || read(&mut f, backup * disk.sector, 512)? != disk.boot {
                return Err(bad());
            }
            write(&mut f, backup * disk.sector, &boot)?;
        }
    }
    if let Some((pos, entry)) = change {
        write(&mut f, pos, &entry)?
    }
    write(&mut f, 0, &boot)?;
    f.sync_all()
}
