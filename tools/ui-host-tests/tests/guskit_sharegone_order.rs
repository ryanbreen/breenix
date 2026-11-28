use libuitest::input::{self, Delivery, Modifier};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};

#[path = "../../../libs/libuitest/src/blocking_action.rs"]
mod blocking_action;
#[path = "../../../userspace/programs/src/guiapps_suite/guskit_save_flow.rs"]
mod save_flow;
#[path = "../../../libs/libuitest/src/session_handle.rs"]
mod session_handle;

struct Fake<'a> {
    recovered: &'a Cell<bool>,
    joined: &'a Cell<bool>,
    failed_node: bool,
    keys: Vec<(u16, bool)>,
    timeline: &'a RefCell<Vec<&'static str>>,
}

impl save_flow::SaveFlow for Fake<'_> {
    fn key_wait_node(
        &mut self,
        code: u16,
        modifiers: &[Modifier],
        node: &str,
        predicate: fn(&Value) -> bool,
    ) -> Result<(), String> {
        assert_eq!(node, "status");
        assert!(!predicate(&json!({"dirty": false, "message": "EIO"})));
        assert!(!predicate(&json!({"dirty": true, "message": "Saved"})));
        assert!(!predicate(&json!({"dirty": true, "message": ""})));
        assert!(predicate(&json!({"dirty": true, "message": "EIO"})));
        let recovered = self.recovered;
        blocking_action::wait(
            self,
            16,
            code,
            modifiers.iter().map(|modifier| match modifier {
                Modifier::Ctrl => 29,
                _ => panic!("unexpected modifier"),
            }),
            |app, code, pressed| {
                app.keys.push((code, pressed));
                Ok(if pressed { u64::from(code) } else { 0 })
            },
            |app| {
                app.timeline.borrow_mut().push("status-commit");
                recovered.set(true);
                if app.failed_node {
                    Err("save result watchdog".into())
                } else {
                    Ok(())
                }
            },
            |serial| {
                if serial == 31 && !recovered.get() {
                    return Err("input unprocessed within 2 s; recovery takes 3 s".into());
                }
                Ok(Delivery { serial, window: 16 })
            },
        )
    }

    fn key(&mut self, code: u16, mods: &[Modifier]) -> Result<(), String> {
        assert_eq!(code, 25);
        assert!(mods.is_empty());
        assert!(self.recovered.get() && self.joined.get());
        self.timeline.borrow_mut().push("tool-key");
        Ok(())
    }

    fn wait_node(&mut self, node: &str, predicate: fn(&Value) -> bool) -> Result<(), String> {
        assert_eq!(node, "status");
        assert!(!predicate(&json!({"tool": "brush", "dirty": true})));
        assert!(!predicate(&json!({"tool": "pencil", "dirty": false})));
        assert!(predicate(&json!({"tool": "pencil", "dirty": true})));
        Ok(())
    }
}

#[test]
fn save_recovery_and_result_precede_normal_input_even_on_error() {
    for failed_node in [false, true] {
        let recovered = Cell::new(false);
        let joined = Cell::new(false);
        let restart = Cell::new(Some(1));
        let timeline = RefCell::new(Vec::new());
        let mut app = Fake {
            recovered: &recovered,
            joined: &joined,
            failed_node,
            keys: Vec::new(),
            timeline: &timeline,
        };
        let result = save_flow::finish(
            &mut app,
            || {
                assert!(recovered.get());
                joined.set(true);
                timeline.borrow_mut().push("join");
                Ok(())
            },
            || restart.set(None),
            |phase| {
                timeline.borrow_mut().push(match phase {
                    "ui-status" => "ui-status",
                    "watcher-done" => "watcher-done",
                    _ => panic!("unexpected phase {phase}"),
                })
            },
        );
        assert_eq!(app.keys, [(29, true), (31, true), (31, false), (29, false)]);
        assert_eq!(restart.get(), None);
        if failed_node {
            assert_eq!(result.unwrap_err(), "save result watchdog");
            assert_eq!(
                *timeline.borrow(),
                ["status-commit", "join", "watcher-done"]
            );
        } else {
            result.unwrap();
            assert_eq!(
                *timeline.borrow(),
                [
                    "status-commit",
                    "ui-status",
                    "join",
                    "watcher-done",
                    "tool-key"
                ]
            );
        }
    }
}

struct Session<'a> {
    processes: &'a Cell<usize>,
    windows: &'a Cell<usize>,
}

impl session_handle::Teardown for Session<'_> {
    fn teardown_session(&mut self) {
        self.processes.set(0);
        self.windows.set(0);
    }
}

#[test]
fn a_failed_case_tears_down_only_its_owned_session() {
    fn failed_case(session: Session<'_>) -> Result<(), String> {
        let _app = session_handle::SessionHandle::Owned(session);
        Err("failed save assertion".into())
    }

    let processes = Cell::new(1);
    let windows = Cell::new(1);
    let mut session = Session {
        processes: &processes,
        windows: &windows,
    };
    drop(session_handle::SessionHandle::Borrowed(&mut session));
    assert_eq!((processes.get(), windows.get()), (1, 1));
    assert!(failed_case(session).is_err());
    assert_eq!((processes.get(), windows.get()), (0, 0));
}
