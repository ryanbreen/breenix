//! Only the host backend may call these POSIX interfaces.
#![cfg(not(target_os = "breenix"))]
use bu_sys::{configuration as conf, processor_count, Timespec};
use std::{
    io::ErrorKind,
    path::Path,
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
};

fn getconf(name: &str, args: &[&str]) -> Vec<u8> {
    let out = Command::new("/usr/bin/getconf")
        .arg(name)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{name}: {:?}", out.stderr);
    out.stdout.strip_suffix(b"\n").unwrap().to_vec()
}

#[test]
fn system_limits() {
    for (key, name) in [
        (2, "CLK_TCK"),
        (30, "PAGESIZE"),
        (83, "_NPROCESSORS_CONF"),
        (84, "_NPROCESSORS_ONLN"),
    ] {
        assert_eq!(
            conf::system(key).unwrap().unwrap().to_string().as_bytes(),
            getconf(name, &[]),
            "{name}"
        );
    }
    assert_eq!(
        processor_count(false),
        usize::from(std::thread::available_parallelism().unwrap())
    );
    assert_eq!(
        processor_count(true) as i64,
        conf::system(83).unwrap().unwrap()
    );
    // The host has no POSIX V8 data model. A Breenix key must not
    // escape as an unrelated native selector or an EINVAL.
    assert_eq!(conf::system(252).unwrap(), None);
    assert_eq!(
        conf::system(-1).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
}

// Run this test with Docker's --cpuset-cpus=0 on a multiprocessor host.
#[cfg(all(target_os = "linux", target_env = "musl"))]
#[test]
fn installed_processors_ignore_affinity() {
    let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").unwrap();
    let installed = cpuinfo
        .lines()
        .filter(|line| line.starts_with("processor"))
        .count();
    assert!(installed > 0);
    assert_eq!(processor_count(true), installed);
    assert_eq!(conf::system(83).unwrap(), Some(installed as i64));
}

#[test]
fn path_limits() {
    for (key, name) in [(3, "NAME_MAX"), (4, "PATH_MAX"), (5, "PIPE_BUF")] {
        assert_eq!(
            conf::path(key, Path::new("."))
                .unwrap()
                .unwrap()
                .to_string()
                .as_bytes(),
            getconf(name, &["."]),
            "{name}"
        );
    }
    let missing = Path::new("Cargo.toml").join("child");
    assert_eq!(
        conf::path(3, &missing).unwrap_err().kind(),
        ErrorKind::NotADirectory
    );
    assert_eq!(
        conf::path(3, Path::new("absent\0file")).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
}

#[test]
fn string_limits() {
    assert_eq!(conf::string(0).unwrap().unwrap().0, getconf("PATH", &[]));
    assert!(conf::string(1168).unwrap().is_none());
    #[cfg(all(target_os = "linux", target_env = "musl"))]
    assert!(conf::string(1140).unwrap().unwrap().0.is_empty());
}

#[test]
fn realtime() {
    let resolution = bu_sys::datetime::resolution().unwrap();
    assert!((1..=1_000_000_000).contains(&resolution.as_nanos()));
    // Reject invalid nanoseconds, even if the caller has clock privileges.
    let invalid = Timespec {
        tv_sec: 0,
        tv_nsec: 1_000_000_000,
    };
    let error = bu_sys::set_clock_time(0, &invalid).unwrap_err();
    assert!(
        matches!(
            error.kind(),
            ErrorKind::InvalidInput | ErrorKind::PermissionDenied
        ),
        "{error}"
    );
}

static SYNC_CALLED: AtomicBool = AtomicBool::new(false);

// Interpose only in this test executable. A raw syscall bypasses this symbol.
#[no_mangle]
extern "C" fn sync() {
    SYNC_CALLED.store(true, Ordering::Relaxed);
}

#[cfg(target_os = "linux")]
static SYNCED_FD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

#[cfg(target_os = "linux")]
#[no_mangle]
extern "C" fn syncfs(fd: i32) -> i32 {
    SYNCED_FD.store(fd, Ordering::Relaxed);
    0
}

// One test, because both calls can reach the same symbol.
#[test]
fn storage() {
    use std::os::fd::AsFd;
    let file = std::fs::File::open("/dev/null").unwrap();
    bu_sys::sync_filesystem(file.as_fd()).unwrap();
    // syncfs(2) flushes one file system. sync(2) also waits for the
    // writes of other programs on the host (#4132).
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        assert_eq!(SYNCED_FD.load(Ordering::Relaxed), file.as_raw_fd());
        assert!(!SYNC_CALLED.load(Ordering::Relaxed));
    }
    #[cfg(not(target_os = "linux"))]
    assert!(SYNC_CALLED.swap(false, Ordering::Relaxed));
    bu_sys::sync_storage();
    assert!(SYNC_CALLED.load(Ordering::Relaxed));
}
