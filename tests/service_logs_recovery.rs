use libbreenix::service_logs::{bound_system_logs, KmsgArrivals, KmsgFollower, Log, LIMIT, SYSTEM_LOG_LIMIT};
use std::{cell::Cell, fs, mem::ManuallyDrop, os::fd::FromRawFd, os::unix::fs::PermissionsExt,
    path::PathBuf, sync::atomic::{AtomicUsize, Ordering}};
static NEXT: AtomicUsize = AtomicUsize::new(0);

std::thread_local! {
    static OWNERSHIP_CALLS: Cell<Option<usize>> = const { Cell::new(None) };
    /// A frozen filesystem refuses init's changes with EAGAIN.
    static FROZEN: Cell<bool> = const { Cell::new(false) };
}

extern "C" {
    #[cfg_attr(target_os = "macos", link_name = "__error")]
    #[cfg_attr(target_os = "linux", link_name = "__errno_location")]
    fn errno_location() -> *mut i32;
}

fn set_errno(value: i32) {
    // SAFETY: the C library returns the calling thread's errno slot.
    unsafe { *errno_location() = value };
}

// This integration-test executable supplies the ownership syscall. The real
// log code still opens, protects, writes, rotates and recovers actual files.
#[no_mangle]
extern "C" fn fchown(fd: i32, uid: u32, gid: u32) -> i32 {
    const EPERM: i32 = 1;
    const EBADF: i32 = 9;
    let refuse = |errno| { set_errno(errno); -1 };
    OWNERSHIP_CALLS.with(|calls| {
        let Some(count) = calls.get() else { return refuse(EPERM) };
        if fd < 0 { return refuse(EBADF); }
        if (uid, gid) != (0, 4) { return refuse(EPERM); }
        if FROZEN.get() { return refuse(if cfg!(target_os = "macos") { 35 } else { 11 }); }
        // SAFETY: the log caller holds this open descriptor throughout the
        // ownership request. ManuallyDrop leaves it owned by that caller.
        let file = ManuallyDrop::new(unsafe { fs::File::from_raw_fd(fd) });
        if !file.metadata().is_ok_and(|meta| meta.permissions().mode() & 0o777 == 0o640) {
            return refuse(EPERM);
        }
        calls.set(Some(count + 1));
        0
    })
}

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("blogd-recovery-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(&path).unwrap();
        OWNERSHIP_CALLS.with(|calls| assert_eq!(calls.replace(Some(0)), None));
        Self(path)
    }
    fn follower(&self) -> KmsgFollower { KmsgFollower::restore(&self.0, &self.0.join("cursor"), "boot").unwrap() }
    fn whole(&self) -> String { fs::read_to_string(self.0.join("kernel.log")).unwrap() }
    fn content(&self) -> String { untimed(&self.whole()) }
}
/// A log without its times.
fn untimed(log: &str) -> String { log.split_inclusive('\n').filter(|line| !line.starts_with("[time] ")).collect() }
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
        let calls = OWNERSHIP_CALLS.with(|calls| calls.replace(None));
        if !std::thread::panicking() {
            assert!(calls.is_some_and(|count| count > 0), "log recovery never requested ownership");
        }
    }
}
fn snapshot(start: u64, bytes: &[u8]) -> String {
    format!("BREENIX-KMSG 1 start={} end={}\n{}", start, start + bytes.len() as u64, bytes.iter().map(|b| format!("{b:02x}")).collect::<String>())
}
#[test]
fn recovers_unpublished_append_and_keeps_stopped_records() {
    use std::io::Write;
    let f = Fixture::new();
    f.follower().apply(&snapshot(0, b"one\n")).unwrap();
    let committed = f.content();
    fs::OpenOptions::new().append(true).open(f.0.join("kernel.log")).unwrap().write_all(b"[kernel] two\n").unwrap();
    let mut follower = f.follower();
    assert_eq!(f.content(), committed);
    follower.apply(&snapshot(0, b"one\ntwo\nthree\n")).unwrap();
    let log = f.content();
    for line in ["one", "two", "three"] { assert_eq!(log.matches(&format!("[kernel] {line}\n")).count(), 1); }
}
#[test]
fn truncates_torn_line() {
    use std::io::Write;
    let f = Fixture::new();
    f.follower().apply(&snapshot(0, b"one\n")).unwrap();
    let committed = f.content();
    fs::OpenOptions::new().append(true).open(f.0.join("kernel.log")).unwrap().write_all(b"[kernel] tor").unwrap();
    drop(f.follower());
    assert_eq!(f.content(), committed);
}
#[test]
fn recovers_interrupted_rotation() {
    let f = Fixture::new();
    let data = format!("{}\n", "a".repeat(1000)).repeat((LIMIT as usize / 1000) - 1);
    f.follower().apply(&snapshot(0, data.as_bytes())).unwrap();
    let committed = f.content();
    fs::rename(f.0.join("kernel.log"), f.0.join("kernel.log.1")).unwrap();
    fs::write(f.0.join("kernel.log"), b"uncommitted\n").unwrap();
    let mut follower = f.follower();
    assert_eq!(f.content(), committed);
    let all = format!("{}next\n", data);
    follower.apply(&snapshot(0, all.as_bytes())).unwrap();
    let combined = format!("{}{}", fs::read_to_string(f.0.join("kernel.log.1")).unwrap(), f.content());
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
    let data = format!("{}\n", "a".repeat(1000)).repeat((LIMIT as usize / 1010) - 1);
    let mut follower = f.follower();
    follower.apply(&snapshot(0, data.as_bytes())).unwrap();
    let committed = f.content();
    let marker = format!("next-{}", "b".repeat(3000));
    let all = format!("{data}{marker}\npar");
    // Fail the real cursor open after the real append, without a timing race.
    fs::create_dir(f.0.join("cursor.new")).unwrap();
    assert!(follower.apply(&snapshot(0, all.as_bytes())).is_err());
    assert_eq!(untimed(&fs::read_to_string(f.0.join("kernel.log.1")).unwrap()), committed);
    drop(follower);
    fs::remove_dir(f.0.join("cursor.new")).unwrap();
    let mut follower = f.follower();
    assert_eq!(f.content(), committed);
    follower.apply(&snapshot(0, all.as_bytes())).unwrap();
    assert!(!f.content().contains("[kernel] par"));
    drop(follower);
    f.follower().apply(&snapshot(0, format!("{all}tial\n").as_bytes())).unwrap();
    let combined = format!("{}{}", fs::read_to_string(f.0.join("kernel.log.1")).unwrap(), f.content());
    assert_eq!(combined.matches(&format!("[kernel] {marker}\n")).count(), 1);
    assert_eq!(combined.matches("[kernel] partial\n").count(), 1);
    assert_eq!(combined.matches(&format!("[kernel] {}\n", "a".repeat(1000))).count(),
        (LIMIT as usize / 1010) - 1);
}

#[test]
fn external_log_changes_do_not_strand_the_cursor() {
    for remove_pins in [false, true] {
        let f = Fixture::new();
        f.follower().apply(&snapshot(0, b"one\n")).unwrap();
        if remove_pins {
            fs::remove_dir_all(f.0.join(".kernel-log-cursor")).unwrap();
        } else {
            fs::write(f.0.join("kernel.log"), b"").unwrap();
        }
        f.follower().apply(&snapshot(0, b"one\ntwo\n")).unwrap();
        let log = f.content();
        assert_eq!(log.matches("[kernel] two\n").count(), 1);
        assert!(!log.contains("[kernel] one\n") || remove_pins);
        if !remove_pins { assert!(log.contains("reason=cursor-output-changed")); }
    }
}

#[test]
fn a_system_log_over_its_limit_moves_on_and_four_older_ones_stay() {
    let f = Fixture::new();
    let read = |name: &str| fs::read(f.0.join(name)).ok();
    let full = |byte: u8| vec![byte; SYSTEM_LOG_LIMIT as usize + 1];
    // Neither file is there, and then one is exactly at its limit.
    bound_system_logs(&f.0).unwrap();
    assert_eq!(fs::read_dir(&f.0).unwrap().count(), 0);
    fs::write(f.0.join("syslog"), &full(b'0')[1..]).unwrap();
    bound_system_logs(&f.0).unwrap();
    assert!(read("syslog.1").is_none());
    for byte in b"abcdef" {
        fs::write(f.0.join("syslog"), full(*byte)).unwrap();
        fs::write(f.0.join("auth.log"), b"one line\n").unwrap();
        bound_system_logs(&f.0).unwrap();
        assert_eq!(read("syslog"), Some(Vec::new()));
    }
    let kept = |index| read(&format!("syslog.{index}")).map(|bytes| bytes[0]);
    assert_eq!([1, 2, 3, 4, 5].map(kept), [Some(b'f'), Some(b'e'), Some(b'd'), Some(b'c'), None]);
    assert_eq!(read("auth.log").unwrap(), b"one line\n");
    for name in ["syslog", "syslog.1"] {
        assert_eq!(fs::metadata(f.0.join(name)).unwrap().permissions().mode() & 0o777, 0o640);
    }
}

#[test]
fn each_file_of_a_log_says_when_its_lines_came() {
    use libbreenix::service_logs::utc;
    for (second, text) in [(0, "1970-01-01T00:00:00Z"), (951_782_399, "2000-02-28T23:59:59Z"), (951_782_400, "2000-02-29T00:00:00Z"),
                           (1_798_675_199, "2026-12-30T23:59:59Z"), (4_107_542_400, "2100-03-01T00:00:00Z")] {
        assert_eq!(utc(second), text);
    }
    let f = Fixture::new();
    let mut log = Log::new(&f.0, "kernel", "boot").unwrap();
    assert!(!f.whole().contains("[time]"));
    // The second ends in between at most a few times, and each time makes one more line.
    let began = std::time::Instant::now();
    for _ in 0..600 { log.record(format!("{}\n", "a".repeat(599)).as_bytes()); }
    let seconds = began.elapsed().as_secs() as usize + 2;
    for name in ["kernel.log", "kernel.log.1"] {
        let text = fs::read_to_string(f.0.join(name)).unwrap();
        assert!(text.len() <= LIMIT as usize);
        // The time of day, and the time since the start with its microseconds.
        let time = text.lines().nth(1).unwrap().strip_prefix("[time] 20").unwrap();
        assert!(time.split_once("Z ").unwrap().1.split_once('.').is_some_and(|(_, micros)| micros.len() == 6), "{time}");
        assert!(text.matches("[time] ").count() <= seconds + 1);
    }
    // The next run's lines are not told by the time of the last run's words, also within one second.
    let times = || f.whole().matches("[time] ").count();
    let before = times();
    log.begin();
    log.record(b"up again\n");
    assert_eq!(times(), before + 1);
}

#[test]
fn a_log_keeps_its_lines_through_a_freeze() {
    let f = Fixture::new();
    let mut log = Log::new(&f.0, "kernel", "boot").unwrap();
    log.record(b"before\n");
    let before = f.content();
    FROZEN.set(true);
    log.record(b"one\n");
    log.retry();
    log.record(b"two\n");
    assert!(log.is_held());
    assert_eq!(f.content(), before);
    FROZEN.set(false);
    log.retry();
    assert!(!log.is_held());
    assert_eq!(f.content(), format!("{before}one\ntwo\n"));
    // What it has no room for is counted, after the lines that it kept.
    FROZEN.set(true);
    let line = [b"x".repeat(999), b"\n".to_vec()].concat();
    for _ in 0..70 { log.record(&line); }
    FROZEN.set(false);
    log.record(b"after\n");
    let content = f.content();
    assert_eq!(content.matches("x\n").count(), 65);
    assert!(content.ends_with("x\n\n[log] lost lines=5 reason=write-error\nafter\n"), "{}", &content[content.len() - 80..]);
}
/// journalctl --rotate gives a log another name. The next line then stands below a time of its own, in the same second too.
#[test]
fn a_new_file_has_a_time_of_its_own() {
    let f = Fixture::new();
    let mut log = Log::new(&f.0, "kernel", "boot").unwrap();
    let mark = || f.whole().lines().find(|line| line.starts_with("[time] ")).map(str::to_owned).unwrap();
    let mut marks = std::collections::BTreeSet::new();
    for file in 0..5 {
        log.record(b"line\n");
        marks.insert(mark());
        fs::rename(f.0.join("kernel.log"), f.0.join(format!("old.{file}"))).unwrap();
    }
    assert_eq!(marks.len(), 5, "{marks:?}");
    log.record(b"line\n");
}
#[test]
fn an_idle_record_device_asks_for_a_snapshot_once_a_minute() {
    use std::io::Write;
    let device = std::env::temp_dir().join(format!("blogd-arrivals-{}", std::process::id()));
    let mut arrivals = KmsgArrivals::new(&device);
    // No such device: every poll takes a snapshot, as it did without records.
    assert!((0..5).all(|_| arrivals.poll(1)));
    fs::write(&device, b"6,1,1,-;boot\n").unwrap();
    // The records there are, the poll after them, and then one beat in 240.
    let mut due = |polls| (0..polls).filter(|_| arrivals.poll(1)).collect::<Vec<usize>>();
    assert_eq!(due(500), [0, 1, 241, 481]);
    fs::OpenOptions::new().append(true).open(&device).unwrap().write_all(b"6,2,2,-;more\n").unwrap();
    assert_eq!(due(200), [0, 1]);
    // One long wait is as good as the beats in it.
    assert!(!arrivals.poll(41));
    assert!(arrivals.poll(1));
    fs::remove_file(&device).unwrap();
}

// fchown(2) reports a refusal as -1 with errno set: EBADF for a bad descriptor,
// EPERM for an ownership or mode the log code must not request.
#[test]
fn refused_ownership_sets_errno() {
    let path = std::env::temp_dir().join(format!("blogd-refusal-{}", std::process::id()));
    let file = fs::File::create(&path).unwrap();
    fs::remove_file(&path).unwrap();
    use std::os::fd::AsRawFd;
    OWNERSHIP_CALLS.with(|calls| calls.set(Some(0)));
    for (mode, fd, uid, gid, errno) in [(0o640, -1, 0, 4, 9), (0o640, file.as_raw_fd(), 0, 0, 1),
                                        (0o644, file.as_raw_fd(), 0, 4, 1)] {
        file.set_permissions(fs::Permissions::from_mode(mode)).unwrap();
        set_errno(0);
        assert_eq!(fchown(fd, uid, gid), -1);
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(errno), "fd={fd} ids={uid}:{gid} mode={mode:o}");
    }
    assert_eq!(OWNERSHIP_CALLS.with(|calls| calls.replace(None)), Some(0));
}
