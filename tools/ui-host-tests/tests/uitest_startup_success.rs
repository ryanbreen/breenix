use std::sync::Mutex;
static OUTPUT: Mutex<String> = Mutex::new(String::new());
static SERIAL: Mutex<()> = Mutex::new(());
static FAIL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
macro_rules! println {($($args:tt)*) => {{$crate::OUTPUT.lock().unwrap().push_str(&format!($($args)*)); $crate::OUTPUT.lock().unwrap().push('\n');}};}
extern crate libuitest as actual_uitest;
extern crate self as breenix_suite;

#[path = "../../../libs/libbreenix/src/suite_values.rs"]
mod suite_values;

type CaseResult = Result<(), String>;
fn monotonic_ns() -> Result<u64, String> {
    Ok(1000)
}
struct Session;
impl Session {
    fn kiosk() -> Result<Self, String> {
        Ok(Self)
    }
    fn desktop() -> Result<Self, String> {
        Ok(Self)
    }
    fn startup_times(&self) -> Vec<(&'static str, u64)> {
        actual_uitest::startup::PHASES
            .iter()
            .enumerate()
            .map(|(i, &p)| (p, if i == 0 { 100 } else { 200 + i as u64 }))
            .collect()
    }
    fn teardown(&mut self) -> CaseResult {
        Ok(())
    }
}
fn first_window(_: &mut Session, title: &str, end: u64) -> CaseResult {
    assert_eq!((title, end), ("startup app", 2000001000));
    if FAIL.load(std::sync::atomic::Ordering::Relaxed) {
        Err("planted startup failure".into())
    } else {
        Ok(())
    }
}
fn check(ok: bool, message: &str) -> CaseResult {
    if ok {
        Ok(())
    } else {
        Err(message.into())
    }
}
pub mod suite {
    pub fn value(name: &str, ns: i64, unit: &str, bound: Option<(i64, i64)>) {
        if name == "startup" {
            assert_eq!((ns, unit, bound), (0, "ns", Some((0, 2_000_000_000))));
        }
        if let Some(text) = super::suite_values::format_value(name, ns, unit, bound) {
            super::OUTPUT
                .lock()
                .unwrap()
                .push_str(&format!("VALUE {text}\n"));
        }
    }
}

#[path = "../../../userspace/programs/src/uitest_suite/comparison_measurement.rs"]
mod comparison_measurement;
#[path = "../../../userspace/programs/src/uitest_suite/startup_case.rs"]
mod startup_case;
use startup_case::start;

#[test]
fn emits_on_success_and_error() {
    let _serial = SERIAL.lock().unwrap();
    for failed in [false, true] {
        for kiosk in [false, true] {
            OUTPUT.lock().unwrap().clear();
            FAIL.store(failed, std::sync::atomic::Ordering::Relaxed);
            assert_eq!(start(kiosk).is_err(), failed);
            let output = OUTPUT.lock().unwrap();
            assert!(
                output.contains("VALUE startup=0ns expect=0..2000000000ns\n"),
                "missing measurement on success or failure: {output}"
            );
            let lines: Vec<_> = output
                .lines()
                .filter(|s| s.starts_with("UITEST_STARTUP "))
                .collect();
            assert_eq!(
                lines.len(),
                1,
                "each start needs one phase line, including passes: {output}"
            );
            let line = lines[0];
            assert!(line.len() < 4096, "unbounded phase record");
            for (i, phase) in actual_uitest::startup::PHASES.iter().enumerate() {
                let ns = if i == 0 { 100 } else { 200 + i as u64 };
                assert!(
                    line.split_whitespace()
                        .any(|s| s == format!("{phase}={ns}")),
                    "missing {phase}: {line}"
                );
            }
        }
    }
}

#[test]
fn comparison_measurement_survives_the_shared_name_validator() {
    let _serial = SERIAL.lock().unwrap();
    OUTPUT.lock().unwrap().clear();
    comparison_measurement::report(123);
    assert_eq!(
        &*OUTPUT.lock().unwrap(),
        "VALUE compare-ns=123ns expect=0..500000000ns\n"
    );
}

#[test]
fn measurement_boundaries() {
    let verdict = actual_uitest::startup::verdict;
    assert!(verdict(400_000_000, true));
    assert!(verdict(1_900_000_000, true));
    assert!(verdict(2_000_000_000, true));
    assert!(!verdict(2_100_000_000, true));
    assert!(!verdict(0, false));
}
