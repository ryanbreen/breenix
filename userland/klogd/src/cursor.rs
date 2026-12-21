//! The sequence cursor and the bounded log file family.
//!
//! `klogd --state CURSOR -f FILE` reads the kernel's non-destructive snapshots
//! (`BREENIX-KMSG 1 start=S end=E`, a newline, and two hex digits per byte) and
//! appends each complete line to FILE as `[kernel] LINE`. FILE stays within
//! LIMIT bytes: it rotates to FILE.1 through FILE.4. The cursor commits the input
//! offset, the partial line, and each file's identity and length together, and
//! hard links under `.NAME-cursor` pin the files it names, so a restart after a
//! crash truncates whatever was appended without a cursor and rolls an
//! interrupted rotation back before reading again.
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub const LIMIT: u64 = 262_144;
pub const ARCHIVES: usize = 4;
pub const LINE_LIMIT: usize = 4096;
/// Where a running kernel publishes its snapshot.
pub const SOURCE: &str = "/proc/kmsg-sequence";

/// The kernel log ring's payload: a 32 KiB ring less the slot that tells a full
/// ring from an empty one.
pub const RING_BYTES: usize = 32 * 1024 - 1;
/// The longest snapshot: its header (at most 80 bytes, with both offsets at 20
/// digits), two hex digits for each byte of a full ring, and the newline.
const SNAPSHOT_LIMIT: usize = 80 + 2 * RING_BYTES + 1;

/// FILE, or FILE.N for the Nth archive.
fn member(path: &Path, index: usize) -> PathBuf {
    if index == 0 {
        return path.to_owned();
    }
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".{index}"));
    name.into()
}

fn directory(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

/// A sibling of FILE named `.NAME` followed by `suffix`.
fn hidden(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(suffix);
    directory(path).join(name)
}

fn protect(file: &fs::File) -> io::Result<()> {
    file.set_permissions(fs::Permissions::from_mode(0o640))?;
    // Root hands the family to group adm (4, the system group from the users
    // design); another user keeps its own files.
    if bu_sys::user_ids().1 == 0 {
        std::os::unix::fs::fchown(file, Some(0), Some(4))?;
    }
    Ok(())
}

/// One bounded file family with one writer.
pub struct Log {
    path: PathBuf,
    header: Vec<u8>,
    lost: u64,
    initialized: bool,
}

impl Log {
    pub fn new(path: &Path, boot: &str) -> io::Result<Self> {
        let mut log = Self {
            path: path.to_owned(),
            header: format!(
                "BREENIX-LOG 1 boot={boot} source=kernel limit={LIMIT} archives={ARCHIVES}\n"
            )
            .into_bytes(),
            lost: 0,
            initialized: false,
        };
        log.append(b"")?;
        Ok(log)
    }

    fn rotate(&mut self) -> io::Result<()> {
        for index in (1..=ARCHIVES).rev() {
            let to = member(&self.path, index);
            match fs::rename(member(&self.path, index - 1), &to) {
                Ok(()) => protect(&OpenOptions::new().append(true).open(&to)?)?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn append(&mut self, data: &[u8]) -> io::Result<()> {
        if !self.initialized {
            fs::create_dir_all(directory(&self.path))?;
            match fs::File::open(&self.path) {
                Ok(file) => {
                    let mut header = Vec::new();
                    file.take(self.header.len() as u64)
                        .read_to_end(&mut header)?;
                    // Another boot's file is archived, not continued.
                    if header != self.header {
                        self.rotate()?;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            self.initialized = true;
        }
        let size = match fs::metadata(&self.path) {
            Ok(m) => m.len(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
            Err(e) => return Err(e),
        };
        let gap = if self.lost > 0 {
            format!("\n[log] lost lines={} reason=write-error\n", self.lost)
        } else {
            String::new()
        };
        if size.max(self.header.len() as u64) + (data.len() + gap.len()) as u64 > LIMIT {
            self.rotate()?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o640)
            .open(&self.path)?;
        protect(&file)?;
        if file.metadata()?.len() == 0 {
            file.write_all(&self.header)?;
        }
        file.write_all(gap.as_bytes())?;
        file.write_all(data)?;
        file.sync_all()?;
        self.lost = 0;
        Ok(())
    }

    pub fn record(&mut self, data: &[u8]) {
        if self.append(data).is_err() {
            let lines = data.iter().filter(|&&b| b == b'\n').count().max(1);
            self.lost = self.lost.saturating_add(lines as u64);
        }
    }
}

/// A stream's bounded partial line. A line longer than LINE_LIMIT is discarded
/// through its newline and reported, rather than truncated or allowed to grow.
#[derive(Default)]
pub struct Lines {
    pending: Vec<u8>,
    discarded: bool,
}

impl Lines {
    fn checkpoint(&self) -> Vec<u8> {
        let mut bytes = vec![u8::from(self.discarded)];
        bytes.extend_from_slice(&self.pending);
        bytes
    }

    fn restore(bytes: &[u8]) -> Option<Self> {
        let (&discarded, pending) = bytes.split_first()?;
        if discarded > 1 || pending.len() > LINE_LIMIT || (discarded == 1 && !pending.is_empty()) {
            return None;
        }
        Some(Self {
            pending: pending.to_vec(),
            discarded: discarded == 1,
        })
    }

    fn feed(&mut self, bytes: &[u8], log: &mut Log) {
        let mut output = Vec::new();
        for &byte in bytes {
            if byte == b'\n' {
                if self.discarded {
                    output.extend_from_slice(
                        b"[log] lost lines=1 stream=kernel reason=line-too-long\n",
                    );
                } else {
                    output.extend_from_slice(b"[kernel] ");
                    output.extend_from_slice(&self.pending);
                    output.push(b'\n');
                }
                self.pending.clear();
                self.discarded = false;
            } else if !self.discarded {
                if self.pending.len() == LINE_LIMIT {
                    self.pending.clear();
                    self.discarded = true;
                } else {
                    self.pending.push(byte);
                }
            }
        }
        if !output.is_empty() {
            log.record(&output);
        }
    }

    fn finish(&mut self, log: &mut Log) {
        if !self.pending.is_empty() || self.discarded {
            self.feed(b"\n", log);
        }
    }
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid kernel log cursor or snapshot",
    )
}

fn longer_than_ring() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "kernel log snapshot longer than the ring",
    )
}

fn hex_digit(digit: u8) -> io::Result<u8> {
    match digit {
        b'0'..=b'9' => Ok(digit - b'0'),
        b'a'..=b'f' => Ok(digit - b'a' + 10),
        b'A'..=b'F' => Ok(digit - b'A' + 10),
        _ => Err(invalid()),
    }
}

/// Decode a snapshot where it lies: its offsets, and how many bytes now open
/// the buffer. Byte i goes to index i, which lies below its own two digits and
/// at or above the digits already read, so each digit is read before the
/// decoded bytes reach it.
fn decode_in_place(buffer: &mut [u8]) -> io::Result<(u64, u64, usize)> {
    let newline = buffer
        .iter()
        .position(|&b| b == b'\n')
        .ok_or_else(invalid)?;
    let header = std::str::from_utf8(&buffer[..newline]).map_err(|_| invalid())?;
    let mut fields = header.split_whitespace();
    let (Some("BREENIX-KMSG"), Some("1"), Some(start), Some(end), None) = (
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
    ) else {
        return Err(invalid());
    };
    let number = |field: &str, key: &str| {
        field
            .strip_prefix(key)
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(invalid)
    };
    let (start, end) = (number(start, "start=")?, number(end, "end=")?);
    let rest = &buffer[newline + 1..];
    let first = newline + 1 + (rest.len() - rest.trim_ascii_start().len());
    let count = rest.trim_ascii().len();
    if count % 2 != 0 || end < start || (count / 2) as u64 != end - start {
        return Err(invalid());
    }
    for i in 0..count / 2 {
        let high = hex_digit(buffer[first + 2 * i])?;
        let low = hex_digit(buffer[first + 2 * i + 1])?;
        buffer[i] = high << 4 | low;
    }
    Ok((start, end, count / 2))
}

/// One buffer that holds the longest snapshot, resident from the start, so the
/// daemon's memory follows neither how full the ring is nor where a pass is.
pub struct Snapshot {
    buffer: Vec<u8>,
}

impl Snapshot {
    pub fn new() -> Self {
        let mut buffer = vec![0; SNAPSHOT_LIMIT];
        bu_sys::klog::make_resident(&mut buffer);
        Self { buffer }
    }

    /// Read the snapshot at `source` and decode it in place.
    fn read(&mut self, source: &Path) -> io::Result<(u64, u64, &[u8])> {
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
        if len > RING_BYTES {
            return Err(longer_than_ring());
        }
        Ok((start, end, &self.buffer[..len]))
    }
}

#[derive(Clone, Copy)]
struct Identity {
    device: u64,
    inode: u64,
    length: u64,
}

impl Identity {
    fn name(self) -> String {
        format!("{}-{}", self.device, self.inode)
    }

    fn of(path: &Path) -> io::Result<Option<Self>> {
        match fs::metadata(path) {
            Ok(m) => Ok(Some(Self {
                device: m.dev(),
                inode: m.ino(),
                length: m.len(),
            })),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn sync_directory(path: &Path) -> io::Result<()> {
    fs::File::open(path)?.sync_all()
}

/// The cursor file: `BREENIX-KMSG-CURSOR 1 boot=B next=N`, one line per family
/// member (`DEVICE INODE LENGTH`, or `-` when absent), then the partial line.
fn parse_cursor(bytes: &[u8]) -> io::Result<(String, u64, Vec<Option<Identity>>, Lines)> {
    let mut parts = bytes.splitn(ARCHIVES + 3, |&b| b == b'\n');
    let mut line = || std::str::from_utf8(parts.next().ok_or_else(invalid)?).map_err(|_| invalid());
    let header: Vec<_> = line()?.split_whitespace().collect();
    if header.len() != 4 || header[..2] != ["BREENIX-KMSG-CURSOR", "1"] {
        return Err(invalid());
    }
    let boot = header[2]
        .strip_prefix("boot=")
        .ok_or_else(invalid)?
        .to_owned();
    let next = header[3]
        .strip_prefix("next=")
        .and_then(|s| s.parse().ok())
        .ok_or_else(invalid)?;
    let mut files = Vec::new();
    for _ in 0..=ARCHIVES {
        let row = line()?;
        if row == "-" {
            files.push(None);
            continue;
        }
        let numbers: Vec<u64> = row
            .split_whitespace()
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map_err(|_| invalid())?;
        let [device, inode, length] = numbers[..] else {
            return Err(invalid());
        };
        files.push(Some(Identity {
            device,
            inode,
            length,
        }));
    }
    let lines = Lines::restore(parts.next().ok_or_else(invalid)?).ok_or_else(invalid)?;
    if files[0].is_none() {
        return Err(invalid());
    }
    Ok((boot, next, files, lines))
}

/// One snapshot consumer. Restore before retrying any failed apply: an append
/// may have reached disk without its cursor.
pub struct Follower {
    log: Log,
    state: PathBuf,
    boot: String,
    next: u64,
    lines: Lines,
    failed: bool,
}

impl Follower {
    pub fn restore(path: &Path, state: &Path, boot: &str) -> io::Result<Self> {
        let mut next = 0;
        let mut lines = Lines::default();
        let mut output_changed = false;
        let pins = hidden(path, "-cursor");
        match fs::read(state) {
            Ok(bytes) => {
                let (saved_boot, saved_next, files, saved_lines) = parse_cursor(&bytes)?;
                // Validate the whole family before rolling any file back: an
                // administrator may have removed the pins or truncated a file.
                let mut sources = Vec::new();
                for (index, saved) in files.iter().enumerate() {
                    let source = match saved {
                        Some(saved) => {
                            let pin = pins.join(saved.name());
                            let candidate = if Identity::of(&pin)?.is_some() {
                                pin
                            } else {
                                member(path, index)
                            };
                            let matches = Identity::of(&candidate)?.is_some_and(|actual| {
                                actual.device == saved.device
                                    && actual.inode == saved.inode
                                    && actual.length >= saved.length
                            });
                            output_changed |= !matches;
                            matches.then_some(candidate)
                        }
                        None => None,
                    };
                    sources.push(source);
                }
                // Pins survive an interrupted rotation; matching live files
                // also suffice when only the pin directory was removed.
                if !output_changed {
                    let temporary = hidden(path, ".restore");
                    for (index, (saved, source)) in files.into_iter().zip(sources).enumerate() {
                        let target = member(path, index);
                        let Some(saved) = saved else {
                            remove(&target)?;
                            continue;
                        };
                        let source = source.ok_or_else(invalid)?;
                        let file = OpenOptions::new().write(true).open(&source)?;
                        file.set_len(saved.length)?;
                        file.sync_all()?;
                        remove(&temporary)?;
                        fs::hard_link(&source, &temporary)?;
                        fs::rename(&temporary, &target)?;
                        // rename(2) keeps both names when they link one inode.
                        remove(&temporary)?;
                    }
                }
                sync_directory(directory(path))?;
                if saved_boot == boot {
                    next = saved_next;
                    lines = saved_lines;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let mut follower = Self {
            log: Log::new(path, boot)?,
            state: state.to_owned(),
            boot: boot.to_owned(),
            next,
            lines,
            failed: false,
        };
        if output_changed {
            follower
                .log
                .append(b"[log] lost lines=unknown reason=cursor-output-changed\n")?;
        }
        follower.publish()?;
        Ok(follower)
    }

    fn publish(&mut self) -> io::Result<()> {
        if self.log.lost != 0 {
            return Err(io::Error::other(
                "kernel log append failed; restore before retrying",
            ));
        }
        let pins = hidden(&self.log.path, "-cursor");
        fs::create_dir_all(&pins)?;
        fs::set_permissions(&pins, fs::Permissions::from_mode(0o700))?;
        let mut retained = Vec::new();
        let mut saved = format!(
            "BREENIX-KMSG-CURSOR 1 boot={} next={}\n",
            self.boot, self.next
        )
        .into_bytes();
        for index in 0..=ARCHIVES {
            let path = member(&self.log.path, index);
            match Identity::of(&path)? {
                Some(m) => {
                    match fs::hard_link(&path, pins.join(m.name())) {
                        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
                        _ => {}
                    }
                    retained.push(m.name());
                    saved.extend_from_slice(
                        format!("{} {} {}\n", m.device, m.inode, m.length).as_bytes(),
                    );
                }
                None => saved.extend_from_slice(b"-\n"),
            }
        }
        saved.extend_from_slice(&self.lines.checkpoint());
        // Persist the append and the rotation names before their cursor.
        sync_directory(&pins)?;
        sync_directory(directory(&self.log.path))?;
        let mut temporary = self.state.as_os_str().to_os_string();
        temporary.push(".new");
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(&saved)?;
        file.sync_all()?;
        fs::rename(&temporary, &self.state)?;
        sync_directory(directory(&self.state))?;
        // Discard pins only after the replacement cursor is durable.
        for entry in fs::read_dir(&pins)? {
            let entry = entry?;
            if !retained
                .iter()
                .any(|name| entry.file_name().as_bytes() == name.as_bytes())
            {
                fs::remove_file(entry.path())?;
            }
        }
        sync_directory(&pins)
    }

    fn guard(&mut self, result: io::Result<()>) -> io::Result<()> {
        self.failed = result.is_err();
        result
    }

    fn check(&self) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::other(
                "restore kernel log follower after an error",
            ));
        }
        Ok(())
    }

    /// Apply one snapshot held in memory.
    pub fn apply(&mut self, snapshot: &[u8]) -> io::Result<()> {
        self.check()?;
        let mut bytes = snapshot.to_vec();
        let result = decode_in_place(&mut bytes)
            .and_then(|(start, end, len)| self.apply_data(start, end, &bytes[..len]));
        self.guard(result)
    }

    /// Read the snapshot at `source` through `snapshot` and apply it.
    pub fn follow(&mut self, snapshot: &mut Snapshot, source: &Path) -> io::Result<()> {
        self.check()?;
        let result = snapshot
            .read(source)
            .and_then(|(start, end, data)| self.apply_data(start, end, data));
        self.guard(result)
    }

    fn apply_data(&mut self, start: u64, end: u64, data: &[u8]) -> io::Result<()> {
        if self.next < start {
            self.lines.finish(&mut self.log);
            if self.log.lost != 0 {
                return Err(io::Error::other("kernel log append failed"));
            }
            self.log.append(
                format!(
                    "[log] lost lines=unknown bytes={} reason=ring-overrun from={} to={}\n",
                    start - self.next,
                    self.next,
                    start
                )
                .as_bytes(),
            )?;
            self.next = start;
            self.publish()?;
        }
        if end > self.next && self.next >= start {
            for chunk in data[(self.next - start) as usize..].chunks(4096) {
                self.lines.feed(chunk, &mut self.log);
                self.next += chunk.len() as u64;
                self.publish()?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "klogd-cursor-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn log(&self) -> PathBuf {
            self.0.join("kernel.log")
        }
        fn follower(&self) -> Follower {
            Follower::restore(&self.log(), &self.0.join("cursor"), "boot").unwrap()
        }
        fn content(&self) -> String {
            fs::read_to_string(self.log()).unwrap()
        }
        fn archive(&self) -> String {
            fs::read_to_string(self.0.join("kernel.log.1")).unwrap()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn snapshot(start: u64, bytes: &[u8]) -> Vec<u8> {
        let mut s = format!(
            "BREENIX-KMSG 1 start={start} end={}\n",
            start + bytes.len() as u64
        );
        for b in bytes {
            s.push_str(&format!("{b:02x}"));
        }
        s.into_bytes()
    }

    #[test]
    fn recovers_unpublished_append_and_keeps_stopped_records() {
        let f = Fixture::new();
        f.follower().apply(&snapshot(0, b"one\n")).unwrap();
        let committed = f.content();
        OpenOptions::new()
            .append(true)
            .open(f.log())
            .unwrap()
            .write_all(b"[kernel] two\n")
            .unwrap();
        let mut follower = f.follower();
        assert_eq!(f.content(), committed);
        follower.apply(&snapshot(0, b"one\ntwo\nthree\n")).unwrap();
        let log = f.content();
        for line in ["one", "two", "three"] {
            assert_eq!(log.matches(&format!("[kernel] {line}\n")).count(), 1);
        }
    }

    #[test]
    fn truncates_torn_line() {
        let f = Fixture::new();
        f.follower().apply(&snapshot(0, b"one\n")).unwrap();
        let committed = f.content();
        OpenOptions::new()
            .append(true)
            .open(f.log())
            .unwrap()
            .write_all(b"[kernel] tor")
            .unwrap();
        drop(f.follower());
        assert_eq!(f.content(), committed);
    }

    #[test]
    fn recovers_interrupted_rotation() {
        let f = Fixture::new();
        let data = format!("{}\n", "a".repeat(1000)).repeat((LIMIT as usize / 1000) - 1);
        f.follower().apply(&snapshot(0, data.as_bytes())).unwrap();
        let committed = f.content();
        fs::rename(f.log(), f.0.join("kernel.log.1")).unwrap();
        fs::write(f.log(), b"uncommitted\n").unwrap();
        let mut follower = f.follower();
        assert_eq!(f.content(), committed);
        let all = format!("{data}next\n");
        follower.apply(&snapshot(0, all.as_bytes())).unwrap();
        let combined = f.archive() + &f.content();
        assert_eq!(combined.matches("[kernel] next\n").count(), 1);
    }

    #[test]
    fn ring_overrun_is_reported() {
        let f = Fixture::new();
        f.follower().apply(&snapshot(10, b"new\n")).unwrap();
        let log = f.content();
        assert!(log.contains("reason=ring-overrun from=0 to=10"));
        assert!(log.contains("[kernel] new\n"));
    }

    #[test]
    fn failed_cursor_publish_rolls_back_real_rotation_and_restores_partial_input() {
        let f = Fixture::new();
        let lines = (LIMIT as usize / 1010) - 1;
        let data = format!("{}\n", "a".repeat(1000)).repeat(lines);
        let mut follower = f.follower();
        follower.apply(&snapshot(0, data.as_bytes())).unwrap();
        let committed = f.content();
        let marker = format!("next-{}", "b".repeat(3000));
        let all = format!("{data}{marker}\npar");
        // Fail the real cursor open after the real append, without a race.
        fs::create_dir(f.0.join("cursor.new")).unwrap();
        assert!(follower.apply(&snapshot(0, all.as_bytes())).is_err());
        assert_eq!(f.archive(), committed);
        drop(follower);
        fs::remove_dir(f.0.join("cursor.new")).unwrap();
        let mut follower = f.follower();
        assert_eq!(f.content(), committed);
        follower.apply(&snapshot(0, all.as_bytes())).unwrap();
        assert!(!f.content().contains("[kernel] par"));
        drop(follower);
        f.follower()
            .apply(&snapshot(0, format!("{all}tial\n").as_bytes()))
            .unwrap();
        let combined = f.archive() + &f.content();
        assert_eq!(combined.matches(&format!("[kernel] {marker}\n")).count(), 1);
        assert_eq!(combined.matches("[kernel] partial\n").count(), 1);
        let line = format!("[kernel] {}\n", "a".repeat(1000));
        assert_eq!(combined.matches(&line).count(), lines);
    }

    #[test]
    fn external_log_changes_do_not_strand_the_cursor() {
        for remove_pins in [false, true] {
            let f = Fixture::new();
            f.follower().apply(&snapshot(0, b"one\n")).unwrap();
            if remove_pins {
                fs::remove_dir_all(f.0.join(".kernel.log-cursor")).unwrap();
            } else {
                fs::write(f.log(), b"").unwrap();
            }
            f.follower().apply(&snapshot(0, b"one\ntwo\n")).unwrap();
            let log = f.content();
            assert_eq!(log.matches("[kernel] two\n").count(), 1);
            assert!(!log.contains("[kernel] one\n") || remove_pins);
            if !remove_pins {
                assert!(log.contains("reason=cursor-output-changed"));
            }
        }
    }

    #[test]
    fn another_boot_starts_a_new_file_and_offset() {
        let f = Fixture::new();
        f.follower().apply(&snapshot(0, b"old\n")).unwrap();
        let mut follower = Follower::restore(&f.log(), &f.0.join("cursor"), "later").unwrap();
        follower.apply(&snapshot(0, b"new\n")).unwrap();
        assert!(f.archive().contains("boot=boot "));
        assert!(f
            .content()
            .starts_with("BREENIX-LOG 1 boot=later source=kernel"));
        assert!(f.content().contains("[kernel] new\n"));
    }

    #[test]
    fn non_utf8_record_bytes_pass_through() {
        let f = Fixture::new();
        f.follower().apply(&snapshot(0, b"a\xff\n")).unwrap();
        assert!(fs::read(f.log())
            .unwrap()
            .windows(12)
            .any(|w| w == b"[kernel] a\xff\n"));
    }
}
