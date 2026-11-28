use std::{collections::BTreeMap, sync::Mutex};
pub struct Fd;
impl Fd {
    const STDOUT: Self = Self;
}
mod io {
    pub fn write(_: super::Fd, _: &[u8]) -> Result<usize, String> {
        panic!("no configured trace in this publication fixture")
    }
}
pub mod startup {
    pub fn phase_line(_: &[(&str, u64)]) -> String {
        unreachable!()
    }
}

#[path = "../../../libs/libbreenix/src/suite_collection.rs"]
pub mod collection;
#[path = "../../../libs/libbreenix/src/suite_result.rs"]
pub mod result;
use collection::{Request, Trigger};
use result::Accounting;

struct Span;
impl Span {
    fn new(_: &str) -> Self {
        Self
    }
}
impl Drop for Span {
    fn drop(&mut self) {}
}

type Channel = ();
type Ownership = ();
type Devices = ();
type SessionEnvironment = Config;

fn startup_phase_record(_: &Option<SessionEnvironment>, _: bool) -> Option<String> {
    None
}

#[path = "../../../libs/libuitest/src/supervisor_collect.rs"]
mod collector;
static EVENTS: Mutex<Vec<&str>> = Mutex::new(Vec::new());
struct Ring;
impl Ring {
    fn dropped(&self) -> u64 {
        0
    }
    fn bytes(&self) -> Vec<u8> {
        b"stderr".to_vec()
    }
}
struct Output {
    ring: Ring,
}
struct Config;
impl Config {
    fn config_root(&self) -> &str {
        "unused"
    }
}
fn teardown(
    _: &mut (),
    _: &mut BTreeMap<u64, Output>,
    _: bool,
    _: Option<u64>,
    _: bool,
    _: &mut (),
    _: &mut Option<()>,
) -> Result<(), String> {
    EVENTS.lock().unwrap().push("teardown");
    Ok(())
}
pub struct Evidence;
impl Evidence {
    pub fn collect(
        &mut self,
        suite: &str,
        case: &str,
        trigger: Trigger,
        stderr: &[(u64, u64, Vec<u8>)],
    ) -> String {
        assert_eq!(stderr[0].2, b"stderr");
        // Stand in for the device producers, but require their publication side effect.
        EVENTS.lock().unwrap().push("synced-renamed");
        format!("SUITE {suite} COLLECT {case} trigger={} screen=at-collection windows=1 remnants=0 artifacts=complete\n",trigger.name())
    }
    pub fn release_remnants(&mut self) {
        EVENTS.lock().unwrap().push("release");
    }
}
fn run() -> Result<String, String> {
    collector::finish(
        Request::Collect(Trigger::Crash),
        collector::Finish {
            output: &mut BTreeMap::from([(17, Output { ring: Ring })]),
            channel: &mut (),
            evidence: &mut Evidence,
            startup_record: &mut None,
            environment: &mut None,
            stopped: false,
            compositor: None,
            init_desktop: false,
            ownership: &mut (),
            devices: &mut None,
        },
    )
}
#[test]
fn collect_then_cleanup_then_done() {
    std::env::set_var("BREENIX_COLLECT_SUITE", "test");
    std::env::set_var("BREENIX_COLLECT_CASE", "runner/death");
    let reply = run().unwrap();
    assert!(reply.ends_with("artifacts=complete\ndone\n"), "{reply}");
    assert_eq!(
        *EVENTS.lock().unwrap(),
        ["synced-renamed", "teardown", "release"]
    );
}
