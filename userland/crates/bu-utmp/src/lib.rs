//! utmp(5) files are fixed-width byte records. The time and session
//! widths differ between the arm64 ABI and the x86 compatibility ABI.
#![forbid(unsafe_code)]
use std::{
    cmp::Ordering,
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::{
        fd::AsFd,
        unix::{
            ffi::OsStrExt,
            fs::{OpenOptionsExt, PermissionsExt},
        },
    },
    path::Path,
    time::{Duration, Instant},
};

pub mod cli;
pub mod message;
pub mod session;
pub const LIVE: &str = "/run/utmp";
pub const HISTORY: &str = "/var/log/wtmp";
pub const FAILED: &str = "/var/log/btmp";
pub const LASTLOG: &str = "/var/log/lastlog";
pub const RUN_LEVEL: i16 = 1;
pub const BOOT: i16 = 2;
pub const NEW_TIME: i16 = 3;
pub const OLD_TIME: i16 = 4;
pub const INIT: i16 = 5;
pub const LOGIN: i16 = 6;
pub const USER: i16 = 7;
pub const DEAD: i16 = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    Compat,
    Wide,
}
impl Layout {
    pub fn native() -> Self {
        if cfg!(target_arch = "aarch64") {
            Self::Wide
        } else {
            Self::Compat
        }
    }
    pub fn size(self) -> usize {
        match self {
            Self::Compat => 384,
            Self::Wide => 400,
        }
    }
    fn word(self) -> usize {
        match self {
            Self::Compat => 4,
            Self::Wide => 8,
        }
    }
    // The smallest block containing whole records of both widths.
    pub const BLOCK: usize = 9600;

    pub fn for_file(file: &mut File) -> io::Result<Self> {
        let len = file.metadata()?.len();
        match (len.is_multiple_of(384), len.is_multiple_of(400)) {
            (true, false) => Ok(Self::Compat),
            (false, true) => Ok(Self::Wide),
            (true, true) if len == 0 => Ok(Self::native()),
            (true, true) => {
                let mut sample = [0; Self::BLOCK];
                file.read_exact(&mut sample)?;
                file.rewind()?;
                Self::detect(&sample)
            }
            _ => Err(invalid()),
        }
    }
    pub fn detect(data: &[u8]) -> io::Result<Self> {
        let mut choices = [
            Self::native(),
            if Self::native() == Self::Wide {
                Self::Compat
            } else {
                Self::Wide
            },
        ];
        // At common multiples prefer the stride whose type fields are plausible.
        choices.sort_by_key(|layout| {
            data.chunks_exact(layout.size())
                .filter(|r| r[0] > 9 || r[1] != 0)
                .count()
        });
        choices
            .into_iter()
            .find(|l| data.len().is_multiple_of(l.size()))
            .ok_or_else(invalid)
    }
    /// The width to read any data at, a file with a partial record at its end
    /// included: the one at which more records begin with a type utmp(5)
    /// names. The length decides only between equals, since a partial record
    /// can bring it to a multiple of the other width.
    pub fn guess(data: &[u8]) -> Self {
        let typed = |layout: Self| {
            data.chunks(layout.size())
                .filter(|r| matches!(r, [1..=9, 0, ..]))
                .count()
        };
        match typed(Self::Wide).cmp(&typed(Self::Compat)) {
            Ordering::Greater => Self::Wide,
            Ordering::Less => Self::Compat,
            Ordering::Equal => Self::detect(data).unwrap_or(Self::native()),
        }
    }
}
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid login record")
}
fn field(data: &[u8]) -> Vec<u8> {
    data.split(|&b| b == 0).next().unwrap_or_default().to_vec()
}
fn put(dst: &mut [u8], src: &[u8]) -> io::Result<()> {
    dst.get_mut(..src.len())
        .ok_or_else(invalid)?
        .copy_from_slice(src);
    Ok(())
}
fn word(b: &[u8]) -> i64 {
    if b.len() == 4 {
        i32::from_le_bytes(b.try_into().unwrap()).into()
    } else {
        i64::from_le_bytes(b.try_into().unwrap())
    }
}
fn store_word(b: &mut [u8], n: i64) -> io::Result<()> {
    if b.len() == 4 {
        put(b, &i32::try_from(n).map_err(|_| invalid())?.to_le_bytes())
    } else {
        put(b, &n.to_le_bytes())
    }
}

#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub kind: i16,
    pub pid: i32,
    pub line: Vec<u8>,
    pub id: [u8; 4],
    pub user: Vec<u8>,
    pub host: Vec<u8>,
    pub termination: i16,
    pub exit: i16,
    pub session: i64,
    pub seconds: i64,
    pub micros: i64,
    pub address: [u8; 16],
}
impl Record {
    pub fn decode(b: &[u8], layout: Layout) -> Self {
        let w = layout.word();
        let addr = 336 + 3 * w;
        Self {
            kind: i16::from_le_bytes(b[..2].try_into().unwrap()),
            pid: i32::from_le_bytes(b[4..8].try_into().unwrap()),
            line: field(&b[8..40]),
            id: b[40..44].try_into().unwrap(),
            user: field(&b[44..76]),
            host: field(&b[76..332]),
            termination: i16::from_le_bytes(b[332..334].try_into().unwrap()),
            exit: i16::from_le_bytes(b[334..336].try_into().unwrap()),
            session: word(&b[336..336 + w]),
            seconds: word(&b[336 + w..336 + 2 * w]),
            micros: word(&b[336 + 2 * w..addr]),
            address: b[addr..addr + 16].try_into().unwrap(),
        }
    }
    pub fn encode(&self, layout: Layout) -> io::Result<Vec<u8>> {
        let mut b = vec![0; layout.size()];
        put(&mut b, &self.kind.to_le_bytes())?;
        put(&mut b[4..], &self.pid.to_le_bytes())?;
        put(&mut b[8..40], &self.line)?;
        put(&mut b[40..44], &self.id)?;
        put(&mut b[44..76], &self.user)?;
        put(&mut b[76..332], &self.host)?;
        put(&mut b[332..], &self.termination.to_le_bytes())?;
        put(&mut b[334..], &self.exit.to_le_bytes())?;
        let w = layout.word();
        for (part, n) in b[336..]
            .chunks_exact_mut(w)
            .zip([self.session, self.seconds, self.micros])
        {
            store_word(part, n)?;
        }
        put(&mut b[336 + 3 * w..], &self.address)?;
        Ok(b)
    }
    pub fn active(&self) -> bool {
        self.kind == USER && !self.user.is_empty()
    }
    pub fn ip(&self) -> std::net::IpAddr {
        if self.address[4..].iter().all(|&x| x == 0) {
            std::net::Ipv4Addr::new(
                self.address[0],
                self.address[1],
                self.address[2],
                self.address[3],
            )
            .into()
        } else {
            self.address.into()
        }
    }
    pub fn tty(&self) -> Option<fs::Metadata> {
        let name = Path::new(OsStr::from_bytes(&self.line));
        if name.as_os_str().is_empty()
            || name
                .components()
                .any(|p| !matches!(p, std::path::Component::Normal(_)))
        {
            return None;
        }
        fs::metadata(Path::new("/dev").join(name)).ok()
    }
}
pub fn read(data: &[u8]) -> io::Result<Vec<Record>> {
    let layout = Layout::detect(data)?;
    Ok(data
        .chunks_exact(layout.size())
        .map(|b| Record::decode(b, layout))
        .collect())
}
pub fn current(file: Option<&OsStr>) -> io::Result<Vec<Record>> {
    if let Some(path) = file {
        return read(&fs::read(path)?);
    }
    #[cfg(any(target_os = "freebsd", target_os = "macos"))]
    return Ok(bu_sys::utmpx::sessions()
        .into_iter()
        .map(|s| Record {
            kind: s.kind,
            seconds: s.seconds,
            pid: s.pid,
            user: s.user,
            line: s.line,
            host: s.host,
            ..Default::default()
        })
        .collect());
    #[cfg(not(any(target_os = "freebsd", target_os = "macos")))]
    match fs::read(LIVE) {
        Ok(b) => read(&b),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}
/// The database who and users list: the live one, or a named FILE read as the
/// reference reads it in the pinned image. A missing FILE (absent-file), a
/// directory (directory-file), and a FILE its caller cannot read
/// (unreadable-file) list no sessions. A FILE is read as whole records, so a
/// partial record at its end is dropped (partial-record) and a FILE shorter
/// than one record lists no sessions (short-file). Any other error reading FILE is
/// reported with its name.
pub fn listing(file: Option<&OsStr>) -> io::Result<Vec<Record>> {
    match file {
        Some(path) => named(path, fs::read(path)),
        None => current(None),
    }
}
fn named(path: &OsStr, data: io::Result<Vec<u8>>) -> io::Result<Vec<Record>> {
    use io::ErrorKind::{IsADirectory, NotFound, PermissionDenied};
    let data = match data {
        Ok(data) => data,
        Err(e) if matches!(e.kind(), NotFound | PermissionDenied | IsADirectory) => {
            return Ok(Vec::new());
        }
        Err(e) => {
            return Err(cli::fail(
                [path.as_bytes(), b": ", bu_diag::file_error(&e).as_bytes()].concat(),
            ));
        }
    };
    let layout = Layout::guess(&data);
    Ok(data
        .chunks_exact(layout.size())
        .map(|b| Record::decode(b, layout))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(name: &[u8]) -> Vec<u8> {
        Record {
            kind: USER,
            user: name.to_vec(),
            ..Default::default()
        }
        .encode(Layout::native())
        .unwrap()
    }

    #[test]
    fn named_file_keeps_whole_records_and_drops_a_partial_tail() {
        let mut data = user(b"zeta");
        data.push(0);
        let rows = named(OsStr::new("partial"), Ok(data)).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].user, b"zeta");
        assert!(named(OsStr::new("short"), Ok(vec![7])).unwrap().is_empty());
    }

    #[test]
    fn a_partial_file_is_read_at_the_width_its_records_have() {
        for layout in [Layout::Compat, Layout::Wide] {
            let row = Record { kind: USER, user: b"zeta".to_vec(), seconds: 5, ..Default::default() };
            let data = row.encode(layout).unwrap().repeat(3);
            // The tail can also bring the length to a multiple of the other
            // width: 1152 is three records of 384 bytes, and 800 two of 400.
            for (whole, tail) in [(2, 100), (2, 352), (1, 368), (2, 32), (1, 16)] {
                let cut = &data[..layout.size() * whole + tail];
                assert!(Layout::guess(cut) == layout, "{whole} records and {tail} bytes");
            }
        }
    }

    #[test]
    fn named_file_reads_captured_errors_as_empty_and_reports_others() {
        use io::ErrorKind::*;
        for kind in [NotFound, PermissionDenied, IsADirectory] {
            assert!(named(OsStr::new("f"), Err(kind.into())).unwrap().is_empty());
        }
        let e = named(
            OsStr::from_bytes(b"bad\xff"),
            Err(io::Error::from_raw_os_error(bu_sys::errno::EIO)),
        )
        .unwrap_err();
        let d = e
            .get_ref()
            .and_then(|i| i.downcast_ref::<cli::Diagnostic>())
            .expect("a diagnostic naming the file");
        assert_eq!(d.text, b"bad\xff: Input/output error");
    }
}
fn writable(path: &Path) -> io::Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    // utmp(5) and wtmp(5) are public. btmp(5) holds what people typed at a
    // login prompt. Set the mode on a new file whatever the caller's umask is.
    if f.metadata()?.len() == 0 {
        let private = path.file_name() == Path::new(FAILED).file_name();
        let mode = if private { 0o600 } else { 0o644 };
        f.set_permissions(fs::Permissions::from_mode(mode))?;
    }
    Ok(f)
}

/// PID 1 must keep serving requests while another process holds the lock.
const NO_WAIT: Duration = Duration::ZERO;
/// Writers hold the lock for one record, so this is long enough for them. A
/// limit is needed because whoever can read a file can hold its lock, and that
/// must not stop logins.
const LOGIN_WAIT: Duration = Duration::from_secs(2);

/// Open a record file and lock it, or fail with `WouldBlock` after `wait`.
fn locked(path: &Path, wait: Duration) -> io::Result<File> {
    let f = writable(path)?;
    let deadline = Instant::now() + wait;
    loop {
        match bu_sys::lock_exclusive(f.as_fd()) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            done => return done.map(|()| f),
        }
    }
}
pub fn append(path: &Path, record: &Record) -> io::Result<()> {
    append_within(path, record, NO_WAIT)
}
fn append_within(path: &Path, record: &Record, wait: Duration) -> io::Result<()> {
    let mut f = locked(path, wait)?;
    let len = f.seek(SeekFrom::End(0))?;
    let layout = Layout::native();
    if !len.is_multiple_of(layout.size() as u64) {
        return Err(invalid());
    }
    let written = f.write_all(&record.encode(layout)?);
    if written.is_err() {
        // A short write on a full disk would misalign the records after it.
        f.set_len(len)?;
    }
    written
}
/// Replace the slot for this four-byte id, or create it under the same lock.
pub fn update(path: &Path, record: &Record) -> io::Result<()> {
    update_within(path, record, NO_WAIT)
}
fn update_within(path: &Path, record: &Record, wait: Duration) -> io::Result<()> {
    let mut file = locked(path, wait)?;
    let layout = Layout::for_file(&mut file)?;
    let mut slot = vec![0; layout.size()];
    for _ in 0..file.metadata()?.len() / layout.size() as u64 {
        file.read_exact(&mut slot)?;
        if slot[40..44] == record.id {
            file.seek(SeekFrom::Current(-(layout.size() as i64)))?;
            break;
        }
    }
    file.write_all(&record.encode(layout)?)
}

/// Close the rows whose process is gone.
pub fn sweep(live: &Path, history: &Path, gone: impl Fn(i32) -> bool) -> io::Result<()> {
    close(live, history, NO_WAIT, |row| {
        matches!(row.kind, INIT | LOGIN | USER) && row.pid > 0 && gone(row.pid)
    })
}

/// Hold the login writers' lock across the check and the replacement. This
/// prevents replacing a new login based on an obsolete PID, and recording one
/// logout twice.
fn close(
    live: &Path,
    history: &Path,
    wait: Duration,
    over: impl Fn(&Record) -> bool,
) -> io::Result<()> {
    let mut file = locked(live, wait)?;
    let layout = Layout::for_file(&mut file)?;
    let mut slot = vec![0; layout.size()];
    for _ in 0..file.metadata()?.len() / layout.size() as u64 {
        file.read_exact(&mut slot)?;
        let mut row = Record::decode(&slot, layout);
        if over(&row) {
            row.kind = DEAD;
            row.user.clear();
            row.host.clear();
            row.address = [0; 16];
            row.seconds = now();
            row.micros = 0;
            // Leave the live slot retryable if history is locked.
            append_within(history, &row, wait)?;
            file.seek(SeekFrom::Current(-(layout.size() as i64)))?;
            file.write_all(&row.encode(layout)?)?;
        }
    }
    Ok(())
}

/// Sparse lastlog table indexed by uid. Widths verified with lastlog -u.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct LastLogin {
    pub seconds: i64,
    pub line: Vec<u8>,
    pub host: Vec<u8>,
}
impl LastLogin {
    fn width(len: u64) -> usize {
        match (len.is_multiple_of(292), len.is_multiple_of(296)) {
            (true, false) => 4,
            (false, true) => 8,
            _ => Layout::native().word(),
        }
    }
    pub fn load(file: &mut File, uid: u32) -> io::Result<Self> {
        let len = file.metadata()?.len();
        let w = Self::width(len);
        let mut b = vec![0; w + 288];
        let at = u64::from(uid) * b.len() as u64;
        if len <= at {
            return Ok(Self::default());
        }
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut b)?;
        Ok(Self {
            seconds: word(&b[..w]),
            line: field(&b[w..w + 32]),
            host: field(&b[w + 32..]),
        })
    }
    pub fn store(&self, path: &Path, uid: u32) -> io::Result<()> {
        let mut file = locked(path, LOGIN_WAIT)?;
        let w = Self::width(file.metadata()?.len());
        let mut b = vec![0; w + 288];
        store_word(&mut b[..w], self.seconds)?;
        put(&mut b[w..w + 32], &self.line)?;
        put(&mut b[w + 32..], &self.host)?;
        file.seek(SeekFrom::Start(u64::from(uid) * b.len() as u64))?;
        file.write_all(&b)
    }
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
pub fn zone() -> bu_time::Zone {
    bu_time::Zone::load(std::env::var("TZ").ok().as_deref())
        .unwrap_or_else(|_| bu_time::Zone::utc())
}
pub fn date(zone: &bu_time::Zone, seconds: i64, fmt: &str) -> String {
    bu_time::Timestamp::new(seconds, 0)
        .and_then(|t| zone.format(t, fmt))
        .unwrap_or_else(|_| "?".into())
}
/// Pad raw login fields without interpreting their encoding.
pub fn column(out: &mut Vec<u8>, field: &[u8], width: usize) {
    out.extend_from_slice(field);
    out.resize(out.len() + width.saturating_sub(field.len()), b' ');
}

pub fn login_time_format() -> &'static str {
    let locale = ["LC_ALL", "LC_TIME", "LANG"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok())
        .find(|value| !value.is_empty());
    match locale.as_deref() {
        None | Some("C" | "POSIX") => "%b %e %H:%M",
        _ => "%Y-%m-%d %H:%M",
    }
}
