//! Bounded persistent logs. One writer owns each file; descriptors are reopened
//! after rotation; services write pipes rather than archive descriptors.
//!
//! A log starts with its header. Its other lines are `[stdout] TEXT`, `[stderr] TEXT`, `[kernel] TEXT`, those of
//! init, and `[log] ...`. A line `[time] 2026-12-29T19:14:03Z 63.042117` says when the lines after it were written:
//! the time of day, and the seconds since the start of the system, which nobody can set. It comes first in each file,
//! again when the second changes, and when the service starts. journalctl(1) goes by it.
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::io::{poll_events::POLLIN, PollFd};

/// The identity of this start of the system, which heads each log. It is the kernel's, in the form
/// that the logs have, and one made up from the clocks if the kernel does not tell.
pub fn boot_id() -> String {
    let id = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default().trim().replace('-', "");
    if id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return format!("{}-{}-{}", &id[..8], &id[8..20], &id[20..]);
    }
    let wall = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    format!("{:x}-{:x}-{:x}", wall.as_secs(), wall.subsec_nanos(), since_start())
}

/// Microseconds since the start of the system, by the clock that nobody can set.
fn since_start() -> u64 {
    #[repr(C)]
    #[derive(Default)]
    struct Timespec { seconds: i64, nanoseconds: i64 }
    extern "C" { fn clock_gettime(clock: i32, time: *mut Timespec) -> i32; }
    const CLOCK_MONOTONIC: i32 = if cfg!(target_os = "macos") { 6 } else { 1 };
    let mut time = Timespec::default();
    // SAFETY: the call writes the seconds and nanoseconds of `time`, or nothing if it fails.
    if unsafe { clock_gettime(CLOCK_MONOTONIC, &mut time) } != 0 { return 0; }
    time.seconds as u64 * 1_000_000 + time.nanoseconds as u64 / 1_000
}

pub const LIMIT: u64 = 262_144;
pub const ARCHIVES: usize = 4;
pub const LINE_LIMIT: usize = 4096;
/// The most that a log keeps for a filesystem that is frozen (fsfreeze(8)).
const HELD_LIMIT: usize = 65_536;

pub struct Log {
    path: PathBuf,
    header: Vec<u8>,
    /// Lines that a frozen filesystem refused, for the next write.
    held: Vec<u8>,
    lost: u64,
    initialized: bool,
    /// What the last `[time]` line says, in the file or in `held`.
    time: Option<Moment>,
}
/// The second of the clock, and the microseconds since the start of the system.
type Moment = (u64, u64);
/// The most that a `[time]` line takes.
const TIME_LINE: usize = "[time] 2026-12-29T19:14:03Z 1234567890.123456\n".len();
fn time_line((second, since): Moment) -> String {
    format!("[time] {} {}.{:06}\n", utc(second), since / 1_000_000, since % 1_000_000)
}
fn now() -> Moment {
    (SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(), since_start())
}

/// A time in seconds from 1970, as ISO 8601 has it.
pub fn utc(second: u64) -> String {
    // The Gregorian calendar repeats after 400 years, and here a year starts in March.
    let days = second / 86_400 + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let shifted = (5 * day + 2) / 153;
    let month = if shifted < 10 { shifted + 3 } else { shifted - 9 };
    format!("{:04}-{month:02}-{:02}T{:02}:{:02}:{:02}Z", era * 400 + year + u64::from(month <= 2),
        day - (153 * shifted + 2) / 5 + 1, second / 3600 % 24, second / 60 % 60, second % 60)
}
impl Log {
    pub fn new(directory: &Path, name: &str, boot: &str) -> io::Result<Self> {
        let mut log = Self::deferred(directory, name, boot);
        log.append(b"")?;
        Ok(log)
    }
    /// Keep consuming pipes when the filesystem is unavailable; later writes retry.
    pub fn deferred(directory: &Path, name: &str, boot: &str) -> Self {
        Self { path: directory.join(format!("{}.log", name)),
            header: format!("BREENIX-LOG 1 boot={} source={} limit={} archives={}\n", boot, name, LIMIT, ARCHIVES).into_bytes(),
            held: Vec::new(), lost: 0, initialized: false, time: None }
    }
    /// A run of the service starts: its lines have a time of their own, and not that of the last run's words.
    pub fn begin(&mut self) { self.time = None; }
    pub fn retry(&mut self) {
        if self.waits() { let _ = self.append(b""); }
    }
    /// Whether `retry` has something to write.
    pub fn waits(&self) -> bool { !self.initialized || self.lost > 0 || self.is_held() }
    /// Whether lines wait for a thaw. A reader that leaves the rest in its pipe loses none.
    pub fn is_held(&self) -> bool { !self.held.is_empty() }
    fn append(&mut self, data: &[u8]) -> io::Result<()> {
        if !self.initialized {
            fs::create_dir_all(self.path.parent().unwrap())?;
            match std::fs::File::open(&self.path) {
                Ok(file) => {
                    let mut header = Vec::new();
                    file.take(self.header.len() as u64).read_to_end(&mut header)?;
                    if header != self.header { rotate(&self.path)?; }
                },
                Err(e) if e.kind() == io::ErrorKind::NotFound => {},
                Err(e) => return Err(e),
            }
            self.initialized = true;
        }
        let size = match fs::metadata(&self.path) {
            Ok(m) => m.len(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
            Err(e) => return Err(e),
        };
        let gap = if self.lost > 0 { format!("\n[log] lost lines={} reason=write-error\n", self.lost) } else { String::new() };
        let mut text = [&self.held, gap.as_bytes(), data].concat();
        let full = size.max(self.header.len() as u64) + (TIME_LINE + text.len()) as u64 > LIMIT;
        if full { rotate(&self.path)?; }
        // A new file has a mark of its own. With that of the one before it, two messages would have the same cursor.
        if (full || size == 0) && !text.is_empty() && !text.starts_with(b"[time] ") {
            text.splice(..0, time_line(*self.time.insert(now())).into_bytes());
        }
        let mut file = OpenOptions::new().create(true).append(true).mode(0o640).open(&self.path)?;
        protect(&file)?;
        if file.metadata()?.len() == 0 { file.write_all(&self.header)?; }
        // One write, so that a freeze in between refuses all of it or nothing.
        file.write_all(&text)?;
        self.held.clear();
        file.sync_all()?;
        self.lost = 0;
        Ok(())
    }
    pub fn record(&mut self, data: &[u8]) {
        let now = now();
        let time = match self.time {
            Some((second, _)) if second == now.0 => String::new(),
            _ => { self.time = Some(now); time_line(now) }
        };
        let data = [time.as_bytes(), data].concat();
        if let Err(error) = self.append(&data) { self.refused(&data, &error); }
    }
    /// Only init gets `WouldBlock` for a file, from a frozen filesystem (kernel/src/fs/vfs/freeze.rs).
    fn refused(&mut self, data: &[u8], error: &io::Error) {
        if error.kind() == io::ErrorKind::WouldBlock && self.lost == 0 && self.held.len() + data.len() <= HELD_LIMIT {
            self.held.extend_from_slice(data);
        } else {
            let lines = data.split_inclusive(|&b| b == b'\n').filter(|line| !line.starts_with(b"[time] "));
            self.lost = self.lost.saturating_add(lines.count().max(1) as u64);
            self.time = None;
        }
    }
}

/// Move `path` to `path.1`, and each archive one number on. The last one goes.
fn rotate(path: &Path) -> io::Result<()> {
    let numbered = |index: usize| {
        let mut name = path.as_os_str().to_os_string();
        if index != 0 { name.push(format!(".{index}")); }
        PathBuf::from(name)
    };
    for index in (1..=ARCHIVES).rev() {
        match fs::rename(numbered(index - 1), numbered(index)) {
            Ok(()) => protect(&OpenOptions::new().append(true).open(numbered(index))?)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {},
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// The logs that syslogd and the account tools write, which open the file for each record.
pub const SYSTEM_LOGS: [&str; 2] = ["syslog", "auth.log"];
pub const SYSTEM_LOG_LIMIT: u64 = 1_048_576;

/// Rotate each of `SYSTEM_LOGS` in `directory` that has grown over its limit.
pub fn bound_system_logs(directory: &Path) -> io::Result<()> {
    for name in SYSTEM_LOGS {
        let path = directory.join(name);
        match fs::metadata(&path) {
            Ok(meta) if meta.len() > SYSTEM_LOG_LIMIT => {
                rotate(&path)?;
                // Its writers would make the file too, but not for the adm group.
                protect(&OpenOptions::new().create(true).append(true).mode(0o640).open(&path)?)?;
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

use std::os::unix::io::AsRawFd;
extern "C" { fn fchown(fd: i32, uid: u32, gid: u32) -> i32; }
fn protect(file: &std::fs::File) -> io::Result<()> {
    file.set_permissions(fs::Permissions::from_mode(0o640))?;
    // adm is the system group from the users design, not a site identity.
    if unsafe { fchown(file.as_raw_fd(), 0, 4) } != 0 { return Err(io::Error::last_os_error()); }
    Ok(())
}

/// A stream's bounded partial line. Oversized lines are discarded through the
/// newline and reported, rather than silently truncated or allowed to grow RAM.
pub struct Lines { pending: Vec<u8>, discarded: bool }
impl Lines {
    pub fn new() -> Self { Self { pending: Vec::new(), discarded: false } }
    pub fn checkpoint(&self) -> Vec<u8> {
        let mut bytes = vec![u8::from(self.discarded)];
        bytes.extend_from_slice(&self.pending);
        bytes
    }
    pub fn restore(bytes: &[u8]) -> Option<Self> {
        let (&discarded, pending) = bytes.split_first()?;
        if discarded > 1 || pending.len() > LINE_LIMIT || (discarded == 1 && !pending.is_empty()) { return None; }
        Some(Self { pending: pending.to_vec(), discarded: discarded == 1 })
    }
    pub fn feed(&mut self, bytes: &[u8], stream: &str, log: &mut Log) {
        self.feed_observed(bytes, stream, log, |_| {});
    }
    /// Observe complete, bounded lines before recording them. Partial or lost lines produce no receipt.
    pub fn feed_observed(&mut self, bytes: &[u8], stream: &str, log: &mut Log, mut observe: impl FnMut(&[u8])) {
        let mut output = Vec::new();
        for &byte in bytes {
            if byte == b'\n' {
                if self.discarded {
                    output.extend_from_slice(format!("[log] lost lines=1 stream={} reason=line-too-long\n", stream).as_bytes());
                } else {
                    observe(&self.pending);
                    output.extend_from_slice(format!("[{}] ", stream).as_bytes());
                    output.extend_from_slice(&self.pending);
                    output.push(b'\n');
                }
                self.pending.clear();
                self.discarded = false;
            } else if !self.discarded {
                if self.pending.len() == LINE_LIMIT { self.pending.clear(); self.discarded = true; }
                else { self.pending.push(byte); }
            }
        }
        // A batch is bounded by the reader's 4096-byte read plus one partial line.
        if !output.is_empty() { log.record(&output); }
    }
    pub fn finish(&mut self, stream: &str, log: &mut Log) {
        if !self.pending.is_empty() || self.discarded { self.feed(b"\n", stream, log); }
    }
}

/// The kernel log ring's payload: kernel/src/log_buffer.rs's `LOG_BUFFER_SIZE` less the
/// slot that tells a full ring from an empty one.
pub const KMSG_RING_BYTES: usize = 32 * 1024 - 1;

/// The longest `/proc/kmsg-sequence` snapshot: its header (at most 80 bytes, with both
/// offsets at 20 digits), two hex digits for each byte of a full ring, and the newline.
const KMSG_SNAPSHOT_LIMIT: usize = 80 + 2 * KMSG_RING_BYTES + 1;
const PAGE: usize = 4096;

/// Reads `/proc/kmsg-sequence` snapshots for a follower, into one buffer that holds the
/// longest snapshot and is made resident when it is made. The ring is bounded, so blogd
/// makes this once, at start: each pass reads into the same pages and decodes there, and
/// blogd's resident memory follows neither how full the ring is nor where in a pass a
/// suite's memory reading lands (DEV-144(2)(b)).
pub struct KmsgSnapshot {
    buffer: Vec<u8>,
}

impl KmsgSnapshot {
    pub fn new() -> Self {
        let mut buffer = vec![0; KMSG_SNAPSHOT_LIMIT];
        make_resident(&mut buffer);
        Self { buffer }
    }

    /// Read the snapshot at `source` and hand `apply` its start and end offsets and bytes.
    /// A snapshot longer than the ring's is invalid: the buffer holds the longest one.
    pub fn read(&mut self, source: &Path, apply: impl FnOnce(u64, u64, &[u8]) -> io::Result<()>) -> io::Result<()> {
        let mut file = fs::File::open(source)?;
        let mut filled = 0;
        while filled < self.buffer.len() {
            match file.read(&mut self.buffer[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        if filled == self.buffer.len() && file.read(&mut [0; 1])? != 0 {
            return Err(longer_than_ring());
        }
        let (start, end, len) = decode_in_place(&mut self.buffer[..filled])?;
        if len > KMSG_RING_BYTES {
            return Err(longer_than_ring());
        }
        apply(start, end, &self.buffer[..len])
    }
}

/// Tells whether the kernel logged anything, by draining a `/dev/kmsg` descriptor,
/// so that an idle machine neither builds nor reads a snapshot. The record device
/// serves the same lines as the snapshot, one record at a time; the snapshot keeps
/// the byte offsets that a follower's cursor is made of.
pub struct KmsgArrivals {
    device: PathBuf,
    file: Option<fs::File>,
    /// Beats until a poll says yes on its own.
    quiet: u32,
}

/// How long news gathers before the next snapshot.
pub const BEAT: Duration = Duration::from_millis(250);
/// Beats after which a snapshot is due without a record: a minute. Not every captured byte
/// belongs to a record.
const QUIET_BEATS: u32 = 240;
/// Records read in one poll. A writer faster than this gets a snapshot meanwhile.
const DRAIN_LIMIT: usize = 4096;

impl KmsgArrivals {
    pub fn new(device: &Path) -> Self {
        Self { device: device.to_owned(), file: None, quiet: 0 }
    }

    /// Wait until a poll may say yes: for a record, up to `most`, or for a beat after a poll that
    /// said yes. `stop` ends it too, once it can be read. Returns the beats that passed, for `poll`.
    pub fn wait(&self, most: Duration, stop: i32) -> u32 {
        let began = Instant::now();
        let soon = self.quiet <= 1 || self.file.is_none();
        let record = self.file.as_ref().filter(|_| !soon).map_or(-1, |file| file.as_raw_fd());
        let mut fds = [stop, record].map(|fd| PollFd { fd, events: POLLIN, revents: 0 });
        let wait = if soon { BEAT } else { most.min(BEAT * self.quiet) };
        if crate::io::poll_ns(&mut fds, Some(wait.as_nanos() as u64)).is_err() {
            std::thread::sleep(BEAT);
        }
        (began.elapsed().as_millis() / BEAT.as_millis()) as u32
    }

    /// Whether a snapshot is due, `beats` after the last poll. The one after a poll that found
    /// records is due too: a record can be published before its bytes are in the snapshot.
    pub fn poll(&mut self, beats: u32) -> bool {
        if self.drain() {
            self.quiet = 1;
            return true;
        }
        self.quiet = self.quiet.saturating_sub(beats);
        if self.quiet == 0 {
            self.quiet = QUIET_BEATS;
            return true;
        }
        false
    }

    /// Read what there is. A device that cannot be opened or read counts as news, so
    /// the follower falls back to its snapshots.
    fn drain(&mut self) -> bool {
        if self.file.is_none() {
            self.file = OpenOptions::new().read(true).custom_flags(crate::fs::O_NONBLOCK as i32).open(&self.device).ok();
        }
        let Some(file) = &mut self.file else { return true };
        let mut record = [0; 8192];
        let mut news = false;
        for _ in 0..DRAIN_LIMIT {
            match file.read(&mut record) {
                Ok(0) => break,
                Ok(_) => news = true,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                // EPIPE: records were overwritten unread. The next read goes on.
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => news = true,
                Err(_) => { self.file = None; return true; }
            }
        }
        news
    }
}

fn longer_than_ring() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "kernel log snapshot longer than the ring")
}

/// Write one byte in each page of `buffer`, so each of its pages is resident from now on.
/// A zero-filled block this large is its own mapping, whose pages become resident only
/// when written.
fn make_resident(buffer: &mut [u8]) {
    let base = buffer.as_mut_ptr();
    // Each PAGE-th byte, then the last: one byte in each page the buffer spans.
    for offset in (0..buffer.len()).step_by(PAGE).chain(buffer.len().checked_sub(1)) {
        // SAFETY: `offset` is below `buffer.len()`. A volatile write, which the
        // compiler keeps though the byte already reads 0.
        unsafe { base.add(offset).write_volatile(0) };
    }
}

fn hex_digit(digit: u8) -> io::Result<u8> {
    match digit {
        b'0'..=b'9' => Ok(digit - b'0'),
        b'a'..=b'f' => Ok(digit - b'a' + 10),
        b'A'..=b'F' => Ok(digit - b'A' + 10),
        _ => Err(invalid_cursor()),
    }
}

/// Decode a snapshot, `BREENIX-KMSG 1 start=S end=E`, a newline and two hex digits per
/// byte, where it lies: its offsets, and how many bytes now open `buffer`. Byte `i` is
/// written at `i`, before its digits at `first + 2i` and after every digit before them,
/// so no digit is overwritten before it is read.
fn decode_in_place(buffer: &mut [u8]) -> io::Result<(u64, u64, usize)> {
    let newline = buffer.iter().position(|&b| b == b'\n').ok_or_else(invalid_cursor)?;
    let header = std::str::from_utf8(&buffer[..newline]).map_err(|_| invalid_cursor())?;
    let mut fields = header.split_whitespace();
    let (Some("BREENIX-KMSG"), Some("1"), Some(start), Some(end), None) =
        (fields.next(), fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return Err(invalid_cursor());
    };
    let start = start.strip_prefix("start=").and_then(|s| s.parse::<u64>().ok()).ok_or_else(invalid_cursor)?;
    let end = end.strip_prefix("end=").and_then(|s| s.parse::<u64>().ok()).ok_or_else(invalid_cursor)?;
    let rest = &buffer[newline + 1..];
    let first = newline + 1 + (rest.len() - rest.trim_ascii_start().len());
    let count = rest.trim_ascii().len();
    if count % 2 != 0 || end < start || (count / 2) as u64 != end - start {
        return Err(invalid_cursor());
    }
    for i in 0..count / 2 {
        let high = hex_digit(buffer[first + 2 * i])?;
        let low = hex_digit(buffer[first + 2 * i + 1])?;
        buffer[i] = high << 4 | low;
    }
    Ok((start, end, count / 2))
}

impl Default for KmsgSnapshot {
    fn default() -> Self {
        Self::new()
    }
}

/// One snapshot consumer. The cursor commits the input offset, partial line and
/// output identity/length together. Restore before retrying any failed apply:
/// an append may have reached disk without its cursor.
pub struct KmsgFollower {
    log: Log,
    state: PathBuf,
    boot: String,
    next: u64,
    lines: Lines,
    failed: bool,
}

use std::os::unix::fs::MetadataExt;

#[derive(Clone, Copy)]
struct LogFile { device: u64, inode: u64, length: u64 }
impl LogFile {
    fn name(self) -> String { format!("{}-{}", self.device, self.inode) }
}

fn remove_log_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn log_file(path: &Path) -> io::Result<Option<LogFile>> {
    match fs::metadata(path) {
        Ok(m) => Ok(Some(LogFile { device: m.dev(), inode: m.ino(), length: m.len() })),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn invalid_cursor() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid kernel log cursor or snapshot")
}

fn log_path(directory: &Path, index: usize) -> PathBuf {
    directory.join(if index == 0 { "kernel.log".into() } else { format!("kernel.log.{}", index) })
}

fn sync_directory(path: &Path) -> io::Result<()> {
    fs::File::open(if path.as_os_str().is_empty() { Path::new(".") } else { path })?.sync_all()
}

impl KmsgFollower {
    pub fn restore(directory: &Path, state: &Path, boot: &str) -> io::Result<Self> {
        let mut next = 0;
        let mut lines = Lines::new();
        let mut output_changed = false;
        match fs::read(state) {
            Ok(bytes) => {
                let mut parts = bytes.splitn(ARCHIVES + 3, |&b| b == b'\n');
                let header = std::str::from_utf8(parts.next().ok_or_else(invalid_cursor)?)
                    .map_err(|_| invalid_cursor())?;
                let fields: Vec<_> = header.split_whitespace().collect();
                if fields.len() != 4 || fields[..2] != ["BREENIX-KMSG-CURSOR", "1"] {
                    return Err(invalid_cursor());
                }
                let saved_boot = fields[2].strip_prefix("boot=").ok_or_else(invalid_cursor)?;
                let saved_next = fields[3].strip_prefix("next=").and_then(|s| s.parse().ok())
                    .ok_or_else(invalid_cursor)?;
                let mut files = Vec::new();
                for _ in 0..=ARCHIVES {
                    let line = std::str::from_utf8(parts.next().ok_or_else(invalid_cursor)?)
                        .map_err(|_| invalid_cursor())?;
                    if line == "-" { files.push(None); }
                    else {
                        let numbers: Vec<u64> = line.split_whitespace().map(str::parse)
                            .collect::<Result<_, _>>().map_err(|_| invalid_cursor())?;
                        if numbers.len() != 3 { return Err(invalid_cursor()); }
                        files.push(Some(LogFile { device: numbers[0], inode: numbers[1], length: numbers[2] }));
                    }
                }
                let saved_lines = Lines::restore(parts.next().ok_or_else(invalid_cursor)?)
                    .ok_or_else(invalid_cursor)?;
                if files[0].is_none() { return Err(invalid_cursor()); }
                // Validate the whole family before rolling any file back. An
                // admin may have removed the pins or truncated a committed log.
                let mut sources = Vec::new();
                for (index, saved) in files.iter().enumerate() {
                    let source = if let Some(saved) = saved {
                        let anchor = directory.join(".kernel-log-cursor").join(saved.name());
                        let path = if log_file(&anchor)?.is_some() { anchor } else { log_path(directory, index) };
                        if log_file(&path)?.is_some_and(|actual| actual.device == saved.device
                            && actual.inode == saved.inode && actual.length >= saved.length) {
                            Some(path)
                        } else { output_changed = true; None }
                    } else { None };
                    sources.push(source);
                }
                // Pins survive interrupted rotation; matching live files also
                // suffice when only the private pin directory was removed.
                for (index, (saved, source)) in files.into_iter().zip(sources).enumerate() {
                    if output_changed { break; }
                    let target = log_path(directory, index);
                    if let Some(saved) = saved {
                        let source = source.ok_or_else(invalid_cursor)?;
                        let file = OpenOptions::new().write(true).open(&source)?;
                        file.set_len(saved.length)?;
                        file.sync_all()?;
                        let temporary = directory.join(".kernel.log.restore");
                        remove_log_file(&temporary)?;
                        fs::hard_link(&source, &temporary)?;
                        fs::rename(&temporary, &target)?;
                        // rename is a no-op when both names already link the inode.
                        remove_log_file(&temporary)?;
                    } else { remove_log_file(&target)?; }
                }
                sync_directory(directory)?;
                if saved_boot == boot { next = saved_next; lines = saved_lines; }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => {},
            Err(e) => return Err(e),
        }
        let mut follower = Self { log: Log::new(directory, "kernel", boot)?,
            state: state.to_owned(), boot: boot.to_owned(), next, lines, failed: false };
        if output_changed {
            follower.log.append(b"[log] lost lines=unknown reason=cursor-output-changed\n")?;
        }
        follower.publish()?;
        Ok(follower)
    }

    fn publish(&mut self) -> io::Result<()> {
        if self.log.lost != 0 {
            return Err(io::Error::other("kernel log append failed; restore before retrying"));
        }
        let directory = self.log.path.parent().unwrap();
        let anchors = directory.join(".kernel-log-cursor");
        fs::create_dir_all(&anchors)?;
        fs::set_permissions(&anchors, fs::Permissions::from_mode(0o700))?;
        let mut retained = Vec::new();
        let mut saved = format!("BREENIX-KMSG-CURSOR 1 boot={} next={}\n", self.boot, self.next).into_bytes();
        for index in 0..=ARCHIVES {
            let path = log_path(directory, index);
            match log_file(&path)? {
                Some(m) => {
                    let name = m.name();
                    match fs::hard_link(&path, anchors.join(&name)) {
                        Ok(()) => {},
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {},
                        Err(e) => return Err(e),
                    }
                    retained.push(name);
                    saved.extend_from_slice(format!("{} {} {}\n", m.device, m.inode, m.length).as_bytes());
                },
                None => saved.extend_from_slice(b"-\n"),
            }
        }
        saved.extend_from_slice(&self.lines.checkpoint());
        // Persist the append and rotation names before committing their cursor.
        sync_directory(&anchors)?;
        sync_directory(directory)?;
        let mut temporary = self.state.as_os_str().to_os_string();
        temporary.push(".new");
        let mut file = OpenOptions::new().write(true).create(true).truncate(true)
            .mode(0o600).open(&temporary)?;
        file.write_all(&saved)?;
        file.sync_all()?;
        fs::rename(&temporary, &self.state)?;
        sync_directory(self.state.parent().unwrap_or(Path::new(".")))?;
        // Only discard pins after the replacement cursor is durable.
        for entry in fs::read_dir(&anchors)? {
            let entry = entry?;
            if !retained.iter().any(|name| entry.file_name() == name.as_str()) {
                fs::remove_file(entry.path())?;
            }
        }
        sync_directory(&anchors)
    }

    pub fn apply(&mut self, snapshot: &str) -> io::Result<()> {
        if self.failed { return Err(io::Error::other("restore kernel log follower after an error")); }
        let mut bytes = snapshot.as_bytes().to_vec();
        let result = decode_in_place(&mut bytes).and_then(|(start, end, len)| self.apply_data(start, end, &bytes[..len]));
        self.failed = result.is_err();
        result
    }

    /// Read the kernel's snapshot at `source` (`/proc/kmsg-sequence`) through `snapshot`
    /// and apply it.
    pub fn follow(&mut self, snapshot: &mut KmsgSnapshot, source: &Path) -> io::Result<()> {
        if self.failed { return Err(io::Error::other("restore kernel log follower after an error")); }
        let result = snapshot.read(source, |start, end, data| self.apply_data(start, end, data));
        self.failed = result.is_err();
        result
    }

    fn apply_data(&mut self, start: u64, end: u64, data: &[u8]) -> io::Result<()> {
        if self.next < start {
            self.lines.finish("kernel", &mut self.log);
            if self.log.lost != 0 { return Err(io::Error::other("kernel log append failed")); }
            self.log.append(format!("[log] lost lines=unknown bytes={} reason=ring-overrun from={} to={}\n",
                start - self.next, self.next, start).as_bytes())?;
            self.next = start;
            self.publish()?;
        }
        if end > self.next && self.next >= start {
            for chunk in data[(self.next - start) as usize..].chunks(4096) {
                self.lines.feed(chunk, "kernel", &mut self.log);
                self.next += chunk.len() as u64;
                self.publish()?;
            }
        }
        Ok(())
    }
}
