use std::{collections::BTreeMap, sync::Mutex};
#[path = "../../../libs/libuitest/src/ownership.rs"]
pub mod ownership;
use ownership::{Custody, Event, Ownership};
static EVENTS: Mutex<Vec<&str>> = Mutex::new(Vec::new());
struct Display;
impl Custody for Display {
    fn take_display(&mut self) -> Result<(), String> {
        EVENTS.lock().unwrap().push("take");
        Ok(())
    }
    fn claim_compositor(&mut self) -> Result<(), String> {
        EVENTS.lock().unwrap().push("claim");
        Ok(())
    }
    fn release_compositor(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn give_display(&mut self) -> Result<(), String> {
        Ok(())
    }
}
#[derive(Debug)]
enum Errno {
    EINTR,
    ECHILD,
    EIO,
}
#[derive(Debug)]
enum Error {
    Os(Errno),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "wait error")
    }
}
mod process {
    use super::*;
    pub const WNOHANG: i32 = 1;
    pub struct Pid(u64);
    impl Pid {
        pub fn raw(&self) -> u64 {
            self.0
        }
    }
    static FIRST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
    pub fn waitpid(_: i32, status: &mut i32, _: i32) -> Result<Pid, Error> {
        if FIRST.swap(false, std::sync::atomic::Ordering::SeqCst) {
            *status = 9;
            Ok(Pid(7))
        } else {
            Err(Error::Os(Errno::ECHILD))
        }
    }
}
struct Output {
    status: Option<i32>,
    stdin: Option<()>,
}
enum Message {
    Exited { pid: u64, status: i32 },
}
struct Channel;
impl Channel {
    fn queue(&mut self, m: &Message) -> Result<(), String> {
        let Message::Exited { pid, status } = m;
        assert_eq!((*pid, *status), (7, 9));
        EVENTS.lock().unwrap().push("exit");
        Ok(())
    }
}
fn outputs(
    output: &mut BTreeMap<u64, Output>,
    _: &mut Channel,
    connected: bool,
) -> Result<(), String> {
    assert!(connected);
    assert_eq!(output[&7].status, Some(9));
    assert!(output[&7].stdin.is_none());
    EVENTS.lock().unwrap().push("output");
    Ok(())
}

#[path = "../../../libs/libuitest/src/supervisor_reap.rs"]
mod reaping;
#[test]
fn reap_recovers_before_reporting() {
    let mut ownership = Ownership::default();
    ownership.apply(Event::Begin, &mut Display).unwrap();
    ownership.apply(Event::Started, &mut Display).unwrap();
    EVENTS.lock().unwrap().clear();
    let mut channel = Channel;
    let mut outputs = BTreeMap::from([(
        7,
        Output {
            status: None,
            stdin: Some(()),
        },
    )]);
    let _interrupted = Error::Os(Errno::EINTR);
    let _io_error = Error::Os(Errno::EIO);
    reaping::reap(
        &mut channel,
        &mut outputs,
        true,
        Some(7),
        &mut ownership,
        true,
    )
    .unwrap();
    assert_eq!(*EVENTS.lock().unwrap(), ["output", "take", "claim", "exit"]);
    assert_eq!(outputs[&7].status, Some(9));
    assert!(outputs[&7].stdin.is_none());
    assert_eq!(ownership.owner(), ownership::Owner::SupervisorHolds);
    ownership.apply(Event::End, &mut Display).unwrap();
    ownership.apply(Event::Reclaim, &mut Display).unwrap();
}

static DRAW: Mutex<Vec<&str>> = Mutex::new(Vec::new());
struct Feed;
struct Screen {
    gui: bool,
    session_active: bool,
    fb: Option<()>,
    area: Option<()>,
    live: bool,
}
mod diagnostics {
    pub fn draw_live(_: &mut (), _: (), _: &()) {
        super::DRAW.lock().unwrap().push("live");
    }
}
mod suite_stage {
    pub fn tick() -> Result<(), String> {
        super::DRAW.lock().unwrap().push("stage");
        Ok(())
    }
}
fn flush_panel(_: &mut ()) {
    DRAW.lock().unwrap().push("flush");
}
impl Screen {
    fn stage_result(&mut self, r: Result<(), String>) {
        r.unwrap();
    }
    fn with_live<R>(_: &Feed, f: impl FnOnce(&()) -> R) -> R {
        f(&())
    }
}
#[path = "../../../libs/libbreenix/src/suite_live_frame.rs"]
mod live_frame;
#[test]
fn panel_stays_quiet_during_a_session() {
    for gui in [false, true] {
        let mut screen = Screen {
            gui,
            session_active: true,
            fb: Some(()),
            area: Some(()),
            live: true,
        };
        DRAW.lock().unwrap().clear();
        screen.frame(&Feed);
        assert!(screen.session_active);
        assert!(
            DRAW.lock().unwrap().is_empty(),
            "runner redrew while session owned the display"
        );
        screen.session_active = false;
        screen.frame(&Feed);
        assert_eq!(
            *DRAW.lock().unwrap(),
            if gui {
                vec!["stage"]
            } else {
                vec!["live", "flush"]
            }
        );
    }
}
