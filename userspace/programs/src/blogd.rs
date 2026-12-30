//! Persistent, bounded kernel logs from non-destructive sequenced proc snapshots, and the
//! limit on the logs that syslogd and the account tools write.
use libbreenix::service_logs::{bound_system_logs, KmsgArrivals, BEAT, KmsgFollower, KmsgSnapshot};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

static STOP: AtomicBool = AtomicBool::new(false);
/// The end of a pipe that `stop` writes to, which ends a wait that begins just after it too.
static STOPPED: AtomicU64 = AtomicU64::new(0);
extern "C" fn stop(_: i32) {
    STOP.store(true, Ordering::Relaxed);
    let _ = libbreenix::io::write(libbreenix::types::Fd::from_raw(STOPPED.load(Ordering::Relaxed)), &[0]);
}
/// How often the logs that others write are bounded.
const BOUND: Duration = Duration::from_secs(10);

fn main() {
    let (stopped, stopping) = libbreenix::io::pipe().expect("blogd stop pipe");
    STOPPED.store(stopping.raw(), Ordering::Relaxed);
    libbreenix::signal::sigaction(libbreenix::signal::SIGTERM,
        Some(&libbreenix::signal::Sigaction::new(stop)), None).expect("blogd stop handler");
    // init publishes it, unless /run could not be written.
    let boot = std::fs::read_to_string("/run/breenix/boot-id").ok().filter(|id| !id.trim().is_empty())
        .unwrap_or_else(libbreenix::service_logs::boot_id);
    let mut directory = PathBuf::from("/var/log");
    let mut state = PathBuf::from(format!("/run/breenix/kmsg-{}", boot.trim()));
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let target = if arg == "--dir" { &mut directory }
            else if arg == "--state" { &mut state }
            else { panic!("usage: blogd [--dir DIR] [--state FILE]") };
        *target = args.next().expect("blogd option requires a path").into();
    }
    let mut follower = None;
    let mut snapshot = KmsgSnapshot::new();
    let mut arrivals = KmsgArrivals::new(Path::new("/dev/kmsg"));
    let mut failures = 0u64;
    let mut unbounded = false;
    let mut bounded = None::<Instant>;
    let mut beats = 0;
    println!("[blogd] logging kernel snapshots boot={}", boot.trim());
    while !STOP.load(Ordering::Relaxed) {
        if bounded.is_none_or(|at| at.elapsed() >= BOUND) {
            bounded = Some(Instant::now());
            let result = bound_system_logs(&directory);
            if let (Err(error), false) = (&result, unbounded) {
                eprintln!("[blogd] system logs are not rotated: {error}");
            }
            unbounded = result.is_err();
        }
        // Without news there is nothing to follow, unless the last try failed.
        if !arrivals.poll(beats) && failures == 0 {
            beats = arrivals.wait(BOUND, stopped.raw() as i32);
            continue;
        }
        let result = (|| -> std::io::Result<()> {
            if follower.is_none() {
                follower = Some(KmsgFollower::restore(&directory, &state, boot.trim())?);
            }
            follower.as_mut().unwrap().follow(&mut snapshot, Path::new("/proc/kmsg-sequence"))
        })();
        if let Err(error) = result {
            // An append may have reached disk without its cursor. Restore the
            // committed files and partial input before the next attempt.
            follower = None;
            failures = failures.saturating_add(1);
            if failures == 1 { eprintln!("[blogd] kernel log unavailable; retrying: {error}"); }
        } else if failures != 0 {
            println!("[blogd] kernel log recovered after failed attempts={failures}");
            failures = 0;
        }
        beats = arrivals.wait(if failures == 0 { BOUND } else { BEAT }, stopped.raw() as i32);
    }
}
