//! Drive real prompt admission and deferred validation with controlled generations.
extern crate self as libbreenix;

use libbui::tree::{Node, Role, Tree};
use serde_json::json;
use std::cell::Cell;
use validation::ValidationQueue;

#[path = "../../../userspace/programs/src/bwm/chrome/frame_text.rs"]
mod frame_text;
#[path = "../../../userspace/programs/src/bwm/chrome/prompt_watch.rs"]
mod prompt_watch;
#[path = "../../../userspace/programs/src/bterm/redraw.rs"]
mod redraw;
#[path = "../../../libs/breengel/src/tree_commit.rs"]
mod tree_commit;
#[allow(dead_code)] // The host checks for ordinary scene validation exercise more queue methods.
#[path = "../../../userspace/programs/src/bwm/chrome/validation.rs"]
mod validation;

#[path = "bwm_prompt_report/chrome.rs"]
mod chrome;

thread_local! {
    static READERS: Cell<u64> = const { Cell::new(0) };
}

mod window {
    pub use breengel_abi as abi;

    pub fn call(op: u32, mapping: &mut abi::MapTree) -> Result<u64, String> {
        assert_eq!(op, abi::op::MAP_TREE);
        assert!(matches!(mapping.id, 7 | 8));
        mapping.addr = mapping.id;
        mapping.len = 4096;
        super::READERS.set(super::READERS.get() + 1);
        Ok(0)
    }
}

mod memory {
    pub fn munmap(address: *mut u8, length: usize) -> Result<(), String> {
        assert!(matches!(address.addr(), 7 | 8));
        assert_eq!(length, 4096);
        super::READERS.set(super::READERS.get() - 1);
        Ok(())
    }
}

mod io {
    pub struct PollFd {
        pub revents: i16,
    }

    pub fn poll(_: &mut [PollFd], timeout_ms: i32) -> Result<usize, String> {
        assert_eq!(timeout_ms, 0);
        Ok(0)
    }
}

#[derive(Clone, Copy)]
struct Pointer;
#[derive(Clone)]
struct Layer;
#[derive(Clone)]
struct PresentedScene {
    layers: Vec<Layer>,
    pointer: Pointer,
}

struct Window {
    window_id: u64,
    frame_checked: bool,
    check_after_ms: u64,
    check_moved: u32,
    creation_order: u32,
    title: [u8; 8],
    title_len: usize,
}
impl Window {
    fn terminal(id: u64, order: u32) -> Self {
        Self {
            window_id: id,
            frame_checked: false,
            check_after_ms: 0,
            check_moved: u32::from(order == 0),
            creation_order: order,
            title: *b"Terminal",
            title_len: 8,
        }
    }
}

enum CheckError {
    Moved(String),
    Failed(String),
}

fn monotonic_ms() -> Option<u64> {
    Some(100)
}
fn cursor_pointer(_: Pointer) -> Option<Pointer> {
    None
}
fn validation_idle(_: &mut [io::PollFd]) -> bool {
    true
}
fn measure_check<T>(check: impl FnOnce() -> T) -> T {
    check()
}

struct Desktop;
impl Desktop {
    fn width(&self) -> usize {
        4
    }
    fn height(&self) -> usize {
        3
    }
}

struct Compositor {
    commit: u64,
    text: String,
    role: Role,
    moved: bool,
    broken: bool,
    calls: Vec<(u64, bool)>,
    desktop: Desktop,
}
impl Compositor {
    fn shown_clients(&self, _: &[Layer], _: Option<Pointer>) -> Vec<(u64, [u32; 4])> {
        vec![(8, [0, 0, 4, 3]), (7, [0, 0, 4, 3])]
    }
    fn sampled_commit(&self, id: u64) -> Option<u64> {
        matches!(id, 7 | 8).then_some(self.commit)
    }
    fn check_while(
        &mut self,
        id: u64,
        _: &[Layer],
        _: Option<Pointer>,
        mut idle: impl FnMut() -> bool,
    ) -> Option<Result<u64, CheckError>> {
        idle().then(|| {
            self.calls.push((id, false));
            Ok(12)
        })
    }
    fn check_area(
        &mut self,
        id: u64,
        _: &[Layer],
        _: Option<Pointer>,
        area: [u32; 4],
        want_tree: bool,
    ) -> Result<(u64, Option<(u64, Vec<u8>)>), CheckError> {
        assert_eq!(area, [0, 0, 4, 3]);
        self.calls.push((id, want_tree));
        if self.broken {
            return Err(CheckError::Failed("pixel mismatch".into()));
        }
        if self.moved {
            return Err(CheckError::Moved("source changed".into()));
        }
        let tree = Tree {
            root: Node {
                key: "grid".into(),
                parent: None,
                role: self.role,
                name: "Terminal".into(),
                value: json!({"cursor":[0,1],"lines":["",self.text]}),
                bounds: [0, 0, 4, 3],
                clip: [0, 0, 4, 3],
                flags: vec![],
            },
            children: vec![],
        };
        let mut page = vec![0; 4096];
        let mut serializations = 0;
        tree_commit::serialize_for_commit(READERS.get(), &mut serializations, || {
            tree.write(&mut page).map(|_| ())
        })
        .unwrap();
        Ok((12, want_tree.then_some((self.commit, page))))
    }
}

fn present(queue: &mut ValidationQueue<PresentedScene>) {
    queue.presented(PresentedScene {
        layers: vec![Layer],
        pointer: Pointer,
    });
}

fn run_scenarios() {
    // A front capture alone leaves semantic serialization disabled.
    let mut serializations = 0;
    tree_commit::serialize_for_commit(0, &mut serializations, || {
        panic!("without a reader there must be no serialized tree")
    })
    .unwrap();
    assert_eq!(serializations, 0);
    assert_eq!(chrome::deferred_checks::CHECK_MOVED_LIMIT, 200);

    for mode in [
        "prompt",
        "empty",
        "moved",
        "broken",
        "other",
        "strict",
        "idle",
        "later-broken",
    ] {
        println!("BEGIN {mode}");
        let strict = mode == "strict";
        let mut queue = ValidationQueue::new();
        present(&mut queue);
        queue.first_frame(8);
        queue.first_frame(7);
        let mut windows = vec![Window::terminal(7, 0)];
        let mut gpu = Compositor {
            commit: 1,
            text: if mode == "prompt" {
                "Starting shell".into()
            } else {
                String::new()
            },
            role: if mode == "other" {
                Role::Window
            } else {
                Role::Terminal
            },
            moved: mode == "moved",
            broken: mode == "broken",
            calls: Vec::new(),
            desktop: Desktop,
        };
        let mut watchers = prompt_watch::Watchers::default();
        use chrome::deferred_checks::{
            expire_prompt_checks, request_first_terminal, run_deferred_check,
        };
        request_first_terminal(&mut watchers, &mut queue, &windows, 0, strict);
        windows.push(Window::terminal(8, 1));
        request_first_terminal(&mut watchers, &mut queue, &windows, 1, strict);
        assert!(
            !queue.prompt_pending(8),
            "a later terminal must not receive a shell prompt check"
        );
        assert_eq!(READERS.get(), u64::from(!strict));
        if !strict {
            assert!(
                redraw::needed(false, 0, false, false, READERS.get() != 0),
                "an idle terminal must publish its tree after its first reader attaches"
            );
        }

        run_deferred_check(&mut queue, &mut gpu, &mut windows, &mut [], false, strict);
        assert!(!gpu.calls.is_empty());
        // Checking a first frame does not cancel a still-empty prompt request.
        queue.retain_clients(|id| windows.iter().any(|w| w.window_id == id));
        run_deferred_check(&mut queue, &mut gpu, &mut windows, &mut [], false, strict);
        if mode == "prompt" {
            gpu.commit = 2;
            gpu.text = "bsh /> \"\\\n>".into();
            present(&mut queue);
            run_deferred_check(&mut queue, &mut gpu, &mut windows, &mut [], false, strict);
        } else if mode == "later-broken" {
            assert!(
                windows[0].frame_checked,
                "the first frame must already be certified"
            );
            gpu.commit = 2;
            gpu.broken = true;
            present(&mut queue);
            run_deferred_check(&mut queue, &mut gpu, &mut windows, &mut [], false, strict);
            assert!(
                !queue.prompt_pending(7),
                "a later-frame pixel mismatch must fail immediately"
            );
        } else if matches!(mode, "empty" | "moved" | "broken") {
            for commit in 2..=201 {
                gpu.commit = commit;
                present(&mut queue);
                run_deferred_check(&mut queue, &mut gpu, &mut windows, &mut [], false, strict);
            }
        }
        if !strict {
            assert_eq!(
                gpu.calls[0],
                (7, true),
                "the prompt client must be the subject with its tree requested"
            );
        }
        if mode == "idle" {
            let calls = gpu.calls.len();
            run_deferred_check(&mut queue, &mut gpu, &mut windows, &mut [], false, strict);
            assert_eq!(
                gpu.calls.len(),
                calls,
                "idle prompt must not read back again"
            );
            assert_eq!(
                queue.prompt_deadline_ms(),
                Some(100 + validation::PROMPT_TIMEOUT_MS)
            );
            expire_prompt_checks(&mut queue, 99 + validation::PROMPT_TIMEOUT_MS);
            assert!(queue.prompt_pending(7), "deadline must not expire early");
        }
        expire_prompt_checks(&mut queue, 100 + validation::PROMPT_TIMEOUT_MS);
        expire_prompt_checks(&mut queue, 101 + validation::PROMPT_TIMEOUT_MS);
        queue.invalidate_scene();
        watchers.retain(|id| queue.prompt_pending(id));
        drop(watchers);
        assert_eq!(
            READERS.get(),
            0,
            "all completed or cancelled watchers must release readers"
        );
        println!("END {mode}");
    }
}

#[test]
fn deferred_prompt_receipts() {
    const CHILD: &str = "BREENIX_BWM_PROMPT_RECEIPTS_CHILD";
    if std::env::var_os(CHILD).is_some() {
        run_scenarios();
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "deferred_prompt_receipts", "--nocapture"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let rows = String::from_utf8(output.stdout).unwrap();
    assert!(
        output.status.success(),
        "{rows}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let section = |mode: &str| {
        rows.split_once(&format!("BEGIN {mode}\n"))
            .unwrap()
            .1
            .split_once(&format!("END {mode}\n"))
            .unwrap()
            .0
    };

    let prompt = section("prompt");
    let prompt_text = serde_json::to_string("bsh /> \"\\\n>").unwrap();
    let receipt = format!("[bwm] terminal prompt read back: window 7, commit 2, 12 pixels exact, row 1 text {prompt_text}\n");
    assert!(!prompt.contains("Starting shell"), "{prompt}");
    assert_eq!(prompt.matches(&receipt).count(), 1, "{prompt}");
    assert_eq!(
        prompt
            .matches("[bwm] composited client frame: window 7 on screen, 12 pixels exact\n")
            .count(),
        1,
        "{prompt}"
    );
    assert!(!prompt.contains("FAILED"), "{prompt}");
    for mode in ["empty", "moved", "broken", "idle", "later-broken", "other"] {
        let report = section(mode);
        assert_eq!(
            report
                .matches("[bwm] terminal prompt check FAILED: window 7:")
                .count(),
            1,
            "{mode}\n{report}"
        );
        assert!(!report.contains("terminal prompt read back:"), "{report}");
    }
    assert!(section("later-broken").contains("pixel mismatch"));
    assert!(!section("later-broken").contains("no prompt verdict"));
    assert!(section("other").contains("captured root is not a terminal"));
    assert!(!section("strict").contains("terminal prompt"));
}
