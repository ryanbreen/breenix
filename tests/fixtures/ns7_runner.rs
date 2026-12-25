use std::sync::atomic::{AtomicI32, Ordering};
static PID: AtomicI32 = AtomicI32::new(1);
use std::sync::Mutex;
static EVENTS: Mutex<Vec<&str>> = Mutex::new(Vec::new());
fn event(s: &'static str) {
    EVENTS.lock().unwrap().push(s);
}
fn emit(s: &str) {
    if s.contains("ELAPSED") {
        event("elapsed");
    }
}
fn ms_since(_: Option<i128>) -> u64 {
    1
}
fn evidence_scanout() {}
fn evidence_transfer() {}
mod process {
    pub fn exit(code: i32) -> ! {
        assert_eq!(code, 0);
        crate::event("exit");
        panic!("exit")
    }
    pub struct Pid(pub i32);
    impl Pid {
        pub fn raw(self) -> i32 {
            self.0
        }
    }
    pub fn getpid() -> Result<Pid, ()> {
        Ok(Pid(super::PID.load(super::Ordering::Relaxed)))
    }
}
mod sequence {
    pub fn is_member() -> bool {
        false
    }
    pub fn finish() {
        panic!("not in a sequence")
    }
}
struct State;
struct Verdict<'a>(&'a str);
struct Feed;
impl Feed {
    fn finish(&mut self, _: String) {}
}
struct Screen {
    gui: bool,
}
impl Screen {
    fn open(_: bool, _: bool) -> Self {
        Self { gui: false }
    }
    fn draw(
        &mut self,
        _: &Suite,
        _: &str,
        _: &str,
        _: &[Vec<State>],
        verdict: Verdict<'_>,
        _: &Feed,
        _: Option<&str>,
    ) {
        assert_eq!(verdict.0, "passed");
        event("draw");
    }
}
mod evidence {
    pub struct Upload;
    impl Upload {
        pub fn capture<A, B>(&mut self, label: &str, _: A, _: B) -> String {
            assert_eq!(label, "suite-final-panel");
            super::event("upload");
            String::new()
        }
    }
}
struct Suite {
    id: &'static str,
    defer_display: bool,
}
impl Suite {
    fn finish(&self, scoped: bool) {
        let mut feed = Feed;
        let mut screen = Screen { gui: false };
        let mut evidence = Some(evidence::Upload);
        self.finish_run(
            None,
            scoped,
            false,
            0,
            true,
            || event("finalize"),
            "title",
            "selected",
            &[],
            Verdict("passed"),
            Some("guskit"),
            &mut feed,
            &mut screen,
            &mut evidence,
        );
    }
}
#[test]
fn publishes_before_exit() {
    let _ = std::panic::catch_unwind(|| {
        Suite {
            id: "gui-apps",
            defer_display: true,
        }
        .finish(true)
    });
    assert_eq!(
        *EVENTS.lock().unwrap(),
        ["elapsed", "finalize", "draw", "upload", "exit"]
    );
    EVENTS.lock().unwrap().clear();
    let _ = std::panic::catch_unwind(|| {
        Suite {
            id: "runner-fixture",
            defer_display: true,
        }
        .finish(true)
    });
    assert_eq!(*EVENTS.lock().unwrap(), ["elapsed", "finalize", "exit"]);
}

/// PID 1 goes on to idle under its final panel. A suite started from a shell ends.
#[test]
fn only_pid_one_stays() {
    for (pid, expected) in [
        (1, &["elapsed", "finalize", "draw", "upload"][..]),
        (9, &["elapsed", "finalize", "draw", "upload", "exit"][..]),
    ] {
        EVENTS.lock().unwrap().clear();
        PID.store(pid, Ordering::Relaxed);
        let stayed = std::panic::catch_unwind(|| {
            Suite {
                id: "files-io",
                defer_display: false,
            }
            .finish(false)
        });
        assert_eq!(stayed.is_ok(), pid == 1);
        assert_eq!(*EVENTS.lock().unwrap(), expected);
    }
    EVENTS.lock().unwrap().clear();
}

include!("../../libs/libbreenix/src/suite_finish.rs");
#[test]
fn ownership_boundary() {
    let records = |id, only, scoped, pid| {
        PID.store(pid, Ordering::Relaxed);
        Suite {
            id,
            defer_display: false,
        }
        .records_memory(scoped, only)
    };
    assert!(!records("runner-fixture", Some("proof"), true, 9));
    assert!(!records("runner-fixture", None, true, 9));
    assert!(records("gui-apps", Some("guskit"), true, 9));
    assert!(records("gui-apps", None, true, 9));
    assert!(records("gui-apps", None, false, 1));
    assert!(!records("gui-apps", Some("proof"), false, 1));
    assert!(!records("gui-apps", None, false, 9));
}
