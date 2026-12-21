//! Local binary stream. Header records the daily date and optional activities.
//! Each sample is length-delimited, including paths and comments.
use super::*;
use std::{fmt, fs::OpenOptions, io::Read, os::fd::AsFd};
const MAGIC: &[u8; 8] = b"BUSA\x01\0\0\0";
const LIMIT: usize = 16 * 1024 * 1024;
const DISK: u8 = 1;
const INT: u8 = 2;
const SNMP: u8 = 4;
const IPV6: u8 = 8;
/// Names cannot hold NUL, so the four system names are NUL-separated.
const SYSTEM: &[u8] = b"system";
/// A restart's CPU count, in decimal.
const CPUS: &[u8] = b"cpus";

#[derive(Debug)]
pub(super) struct FileError(PathBuf, bool);
impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("activity file error")
    }
}
impl std::error::Error for FileError {}
impl FileError {
    pub(super) fn print(&self) -> ExitCode {
        let mut err = io::stderr().lock();
        let _ = err.write_all(if self.1 {
            b"Invalid system activity file: "
        } else {
            b"Cannot open "
        });
        let _ = err.write_all(self.0.as_os_str().as_bytes());
        let _ = err.write_all(if self.1 {
            b"\n"
        } else {
            b": No such file or directory\n"
        });
        ExitCode::from(if self.1 { 3 } else { 2 })
    }
}
fn failure(path: &Path, corrupt: bool) -> io::Error {
    io::Error::other(FileError(path.into(), corrupt))
}
#[derive(Clone)]
pub(super) struct Record {
    pub time: u64,
    pub fields: BTreeMap<Vec<u8>, Vec<u8>>,
}
fn take<const N: usize>(r: &mut impl Read) -> Result<[u8; N]> {
    let mut buf = [0; N];
    r.read_exact(&mut buf)?;
    Ok(buf)
}
impl Record {
    pub fn new(time: u64) -> Self {
        Self {
            time,
            fields: BTreeMap::new(),
        }
    }
    pub fn get(&self, key: &[u8]) -> &[u8] {
        self.fields.get(key).map_or(&[], Vec::as_slice)
    }
    /// The system that took the sample, which a replay reports instead of
    /// the system reading the file. Samples written before this field
    /// existed return no system.
    pub fn system(&self) -> Option<System> {
        let mut parts = self.fields.get(SYSTEM)?.split(|&b| b == 0);
        let system = [(); 4].map(|_| parts.next().map(<[u8]>::to_vec));
        match (system, parts.next()) {
            ([Some(os), Some(host), Some(release), Some(arch)], None) => {
                Some([os, host, release, arch])
            }
            _ => None,
        }
    }
    /// Samples hold counters and comments hold text. Any other record marks
    /// a restart, including the empty ones written before restarts held
    /// their system and CPU count.
    pub fn is_restart(&self) -> bool {
        !self.fields.contains_key(b"stat".as_slice())
            && !self.fields.contains_key(b"comment".as_slice())
    }
    /// The CPU count a restart recorded, if it holds one. Restarts written
    /// before they held a count, and those from hosts without one, do not.
    pub fn cpus(&self) -> Option<usize> {
        std::str::from_utf8(self.fields.get(CPUS)?)
            .ok()?
            .parse()
            .ok()
    }
    /// A restart names the system and its CPU count, so a report can show
    /// them with no sample after it, as the reference's restart records do.
    /// A host with no proc(5) stat file (macOS) records no count, and a
    /// report then omits the count from that restart's line.
    pub fn restart(time: u64) -> Result<Self> {
        let mut rec = Self::new(time);
        rec.fields.insert(SYSTEM.to_vec(), live_system()?.join(&0));
        let stat = match fs::read(root().procfs().join("stat")) {
            Ok(stat) => stat,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(rec),
            Err(e) => return Err(e),
        };
        let cpus = lines(&stat)
            .filter(|l| l.starts_with(b"cpu"))
            .count()
            .saturating_sub(1);
        rec.fields
            .insert(CPUS.to_vec(), cpus.to_string().into_bytes());
        Ok(rec)
    }
    pub fn sample(flags: u8) -> Result<Self> {
        let p = root();
        let mut rec = Self::new(seconds()?);
        rec.fields.insert(SYSTEM.to_vec(), live_system()?.join(&0));
        for (file, bit) in [
            ("stat", 0),
            ("uptime", 0),
            ("vmstat", 0),
            ("meminfo", 0),
            ("loadavg", 0),
            ("net/dev", 0),
            ("diskstats", DISK),
            ("interrupts", INT),
            ("net/snmp", SNMP),
            ("net/snmp6", IPV6),
        ] {
            if bit != 0 && flags & bit == 0 {
                continue;
            }
            match fs::read(p.procfs().join(file)) {
                Ok(data) => {
                    rec.fields.insert(file.as_bytes().to_vec(), data);
                }
                Err(e) if matches!(file, "stat" | "uptime") => return Err(e),
                Err(_) => (),
            }
        }
        Ok(rec)
    }
    pub fn write(&self, w: &mut impl Write) -> Result<()> {
        let mut data = self.time.to_le_bytes().to_vec();
        for (key, v) in &self.fields {
            if key.len() > 255 || v.len() > LIMIT {
                return Err(invalid());
            }
            data.push(key.len() as u8);
            data.extend_from_slice(&(v.len() as u32).to_le_bytes());
            data.extend_from_slice(key);
            data.extend_from_slice(v);
        }
        if data.len() > LIMIT {
            return Err(invalid());
        }
        w.write_all(&(data.len() as u32).to_le_bytes())?;
        w.write_all(&data)
    }
    pub fn read(r: &mut impl Read) -> Result<Option<Self>> {
        let mut size = [0; 4];
        if r.read(&mut size[..1])? == 0 {
            return Ok(None);
        }
        r.read_exact(&mut size[1..])?;
        let n = u32::from_le_bytes(size) as usize;
        if !(8..=LIMIT).contains(&n) {
            return Err(invalid());
        }
        let mut buf = vec![0; n];
        r.read_exact(&mut buf)?;
        let mut s = &buf[..];
        let mut rec = Self::new(u64::from_le_bytes(take(&mut s)?));
        while !s.is_empty() {
            let k = take::<1>(&mut s)?[0] as usize;
            let v = u32::from_le_bytes(take(&mut s)?) as usize;
            if k == 0 || k + v > s.len() {
                return Err(invalid());
            }
            if rec
                .fields
                .insert(s[..k].to_vec(), s[k..k + v].to_vec())
                .is_some()
            {
                return Err(invalid());
            }
            s = &s[k + v..]
        }
        Ok(Some(rec))
    }
}
pub(super) fn dir() -> PathBuf {
    env::var_os("SA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/var/log/sa".into())
}
pub(super) fn daily(dir: &Path, t: u64, long: bool) -> Result<PathBuf> {
    Ok(dir.join(format!(
        "sa{}",
        stamp(t, if long { "%Y%m%d" } else { "%d" })?
    )))
}
fn read_header(r: &mut impl Read) -> Result<([u8; 8], u8)> {
    if &take::<8>(r)? != MAGIC {
        return Err(invalid());
    }
    let day = take::<8>(r)?;
    let flags = take::<1>(r)?[0];
    if !day.iter().all(u8::is_ascii_digit) || flags > 15 {
        return Err(invalid());
    }
    Ok((day, flags))
}
pub(super) fn open(path: &Path) -> Result<fs::File> {
    let mut f = fs::File::open(path).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            failure(path, false)
        } else {
            e
        }
    })?;
    read_header(&mut f).map_err(|_| failure(path, true))?;
    Ok(f)
}
fn write_header(w: &mut impl Write, date: &str, flags: u8) -> Result<()> {
    w.write_all(MAGIC)?;
    w.write_all(date.as_bytes())?;
    w.write_all(&[flags])
}
fn metrics(o: &Args) -> Result<u8> {
    let mut flags = 0;
    if let Some(keys) = o.value(b'S') {
        for key in keys.split(|&x| x == b',') {
            flags |= match key {
                b"ALL" | b"XALL" => 15,
                b"DISK" | b"XDISK" => DISK,
                b"INT" => INT,
                b"SNMP" => SNMP,
                b"IPV6" => IPV6,
                _ => return Err(bad()),
            };
        }
    }
    Ok(flags)
}
pub(super) fn append(
    path: &Path,
    daily: bool,
    date: u64,
    o: &Args,
    mut flags: u8,
    build: impl FnOnce(u8) -> Result<Record>,
) -> Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .read(true)
        .open(path)?;
    if o.has(b'L') {
        bu_sys::lock_exclusive(file.as_fd())?
    }
    let day = stamp(date, "%Y%m%d")?;
    let mut replace = file.metadata()?.len() == 0;
    if !replace {
        match read_header(&mut file) {
            Ok((prev, _)) if daily && prev[..6] != day.as_bytes()[..6] => replace = true,
            Ok((_, saved)) => flags = saved,
            Err(_) if o.has(b'F') => replace = true,
            Err(_) => return Err(failure(path, true)),
        }
    }
    let rec = build(flags)?;
    let mut bytes = vec![];
    if replace {
        write_header(&mut bytes, &day, flags)?
    }
    rec.write(&mut bytes)?;
    if replace {
        file.set_len(0)?
    }
    file.write_all(&bytes)?;
    if o.has(b'f') {
        file.sync_data()?
    }
    Ok(())
}
pub(super) fn collect(name: &str, o: &Args, w: &mut impl Write) -> Result<()> {
    let wrapper = name == "sa1";
    if o.operands.len() > usize::from(!wrapper)
        || (!o.numbers.is_empty() && o.interval() == 0)
        || [b'b', b's', b'r'].iter().filter(|&&f| o.has(f)).count() > 1
    {
        return Err(bad());
    }
    // The first cron invocation can be a boot marker. Select disk counters
    // then, since the header controls every subsequent append that day.
    let flags = if wrapper && !o.has(b'S') {
        DISK
    } else {
        metrics(o)?
    };
    let dest = if wrapper {
        Some(dir())
    } else {
        o.operands
            .first()
            .map(|v| if v == "-" { dir() } else { PathBuf::from(v) })
    };
    let is_daily = wrapper
        || o.operands.first().is_some_and(|s| s == "-")
        || dest.as_ref().is_some_and(|p| p.is_dir());
    let marker = o.numbers.is_empty() && (!wrapper || o.has(b'b') || o.has(b's') || o.has(b'C'));
    for i in 0..o.count() {
        if i > 0 {
            wait(o.interval())?
        }
        let now = seconds()?;
        let date = if o.has(b'r') {
            now.saturating_sub(86400)
        } else {
            now
        };
        let build = |bits| {
            if !marker {
                return Record::sample(bits);
            }
            let Some(v) = o
                .value(b'C')
                .or_else(|| o.has(b's').then_some(b"Sleep mode".as_slice()))
            else {
                return Record::restart(now);
            };
            let mut rec = Record::new(now);
            rec.fields.insert(b"comment".to_vec(), v.to_vec());
            Ok(rec)
        };
        if let Some(ref dst) = dest {
            let path = if is_daily {
                daily(dst, date, o.has(b'D'))?
            } else {
                dst.clone()
            };
            if let Err(e) = append(&path, is_daily, date, o, flags, build) {
                if !(o.has(b'L')
                    && !marker
                    && e.kind() == io::ErrorKind::WouldBlock
                    && path.metadata()?.len() > 17)
                {
                    return Err(e);
                }
            }
        } else {
            if i == 0 {
                write_header(w, &stamp(date, "%Y%m%d")?, flags)?
            }
            build(flags)?.write(w)?;
            w.flush()?
        }
    }
    Ok(())
}
