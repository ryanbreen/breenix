#!/usr/bin/env python3
"""Exercise the production SNTP polling loop with a virtual clock and sources."""

from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]

# Compile the actual polling loop, replacing only its clock, source discovery
# and network exchange. No privileged clock or filesystem syscall runs here.
source = (ROOT / "userspace/programs/src/ntp_client.rs").read_text()
polling = source[source.index("    let mut retry = 16;"):source.index("\nfn main()")]
harness = r'''
use std::cell::{Cell, RefCell};
const POLL: u64 = 3600;
const ASK_AGAIN: u64 = 17;
const LOOK: u64 = 10_000;
thread_local! {
    static NOW: Cell<u64> = const { Cell::new(0) };
    static DISCOVERY: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
    /// When somebody sets the clock.
    static SET: Cell<u64> = const { Cell::new(u64::MAX) };
}
struct Clock;
impl Clock {
    fn is_set(&mut self) -> bool { SET.with(|at| mono() >= at.get() && at.replace(u64::MAX) != u64::MAX) }
}
fn mono() -> u64 { NOW.with(Cell::get) }
fn sleep(ms: u64) { NOW.with(|t| t.set(t.get() + ms * 1_000_000)); }
struct State { syncs: u64, last: u64 }
impl State { fn load() -> Self { Self { syncs: 0, last: 0 } } }
fn sources() -> Result<(Vec<String>, &'static str), String> {
    DISCOVERY.with(|calls| {
        let mut calls = calls.borrow_mut();
        calls.push(mono());
        if calls.len() < 3 { Err("no site or DHCP SNTP servers".into()) }
        else { Ok((vec!["time.example.invalid".into()], "site")) }
    })
}
#[derive(PartialEq)]
enum Outcome { Synchronized, Unconfirmed }
struct Rate;
/// The first answer fits nothing known, and the one after it does. State above says that this
/// one came at 0, from where the hour counts.
fn synchronize(name: &str, port: u16, source: &str, rate: Option<&mut Rate>, _: &mut Clock) -> Result<Outcome, String> {
    assert_eq!((name, port, source, rate.is_some()), ("time.example.invalid", 123, "site", true));
    match mono() / 1_000_000_000 {
        48 => Ok(Outcome::Unconfirmed),
        65 => Ok(Outcome::Synchronized),
        3600 => panic!("asked an hour later"),
        other => panic!("asked at {other}"),
    }
}
fn poll(once: bool) -> Result<(), String> {
    let server: Option<String> = None;
    let port = 123;
    let mut rate = if once { None } else { Some(Rate) };
    let (mut clock, anew) = (Clock, false);
''' + polling + r'''
#[test]
fn daemon_retries_discovery_then_uses_new_configuration() {
    let gone = std::panic::catch_unwind(|| poll(false)).unwrap_err();
    assert_eq!(gone.downcast_ref(), Some(&"asked an hour later"));
    DISCOVERY.with(|calls| assert_eq!(*calls.borrow(), [0, 16, 48, 65, 3600].map(|at| at * 1_000_000_000)));
}
#[test]
fn a_clock_that_somebody_set_is_not_left_for_an_hour() {
    SET.with(|at| at.set(100 * 1_000_000_000));
    let gone = std::panic::catch_unwind(|| poll(false)).unwrap_err();
    assert_eq!(gone.downcast_ref::<String>().unwrap(), "asked at 105");
}
#[test]
fn once_reports_missing_sources_without_retrying() {
    assert_eq!(poll(true), Err("no site or DHCP SNTP servers".into()));
    DISCOVERY.with(|calls| assert_eq!(*calls.borrow(), [0]));
}
'''

if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="breenix-ntp-retry-") as directory:
        path = Path(directory)
        (path / "check.rs").write_text(harness)
        subprocess.run(["rustc", "--edition=2021", "--test", "-Dwarnings",
                        str(path / "check.rs"), "-o", str(path / "check")], check=True)
        raise SystemExit(subprocess.call([str(path / "check")]))
