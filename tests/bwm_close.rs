//! bwm's close rule and its own dialogs: the question about a stuck app (ruling DEV-658), driven
//! the way bwm drives them against an app that handles its events, or has stopped handling them,
//! and why a program did not open.
#[path = "../userspace/programs/src/bwm/close.rs"]
mod close;
#[path = "../userspace/programs/src/bwm/question.rs"]
mod question;

use close::{Close, Shown};
use libbui::{input::Key, KeyInput, Theme};
use question::{Question, DISMISS, FORCE_QUIT};

const S: u64 = 1_000_000_000;
const BWM: u32 = 1;
const APP: u32 = 42;
const WINDOW: u64 = 7;

/// An app with unsaved work: a close request opens its question, and one over the open question
/// is handled without a new frame. A hung app leaves its events in the queue.
#[derive(Default)]
struct App {
    hung: bool,
    commit: u64,
    handled: u64,
    question: bool,
    asked: u32,
}

impl App {
    fn shown(&self) -> Vec<Shown> {
        vec![Shown { window: WINDOW, commit: self.commit, handled: self.handled }]
    }
    fn close_requested(&mut self) {
        if self.hung { return; }
        self.handled += 1;
        if !self.question {
            (self.question, self.asked) = (true, self.asked + 1);
            self.commit += 1;
        }
    }
    fn cancel(&mut self) {
        self.question = false;
        self.handled += 1;
        self.commit += 1;
    }
    /// A close: bwm looks at the app, then sends the request. Whether bwm asks to force it.
    fn close(&mut self, close: &mut Close, now: u64) -> bool {
        let asks = close.request(WINDOW, APP, self.shown(), now);
        self.close_requested();
        asks
    }
}

#[test]
fn an_answering_app_is_asked_again_and_never_offered_force_quit() {
    let (mut close, mut app) = (Close::for_process(BWM), App::default());
    // Close, Cancel, close: the app asks its question both times.
    assert!(!app.close(&mut close, 10 * S));
    app.cancel();
    assert!(!app.close(&mut close, 11 * S));
    assert_eq!(app.asked, 2);
    // Closing over the open question, at once and minutes later, keeps the app.
    for now in [11 * S + 1, 60 * S, 600 * S] {
        assert!(!app.close(&mut close, now));
    }
    assert!(app.question);
    assert_eq!((close.asking(), close.force_quit(&app.shown(), 601 * S)), (None, None));
}

#[test]
fn a_stuck_app_is_offered_force_quit_and_killed_only_by_it() {
    let (mut close, mut app) = (Close::for_process(BWM), App { hung: true, ..App::default() });
    assert!(!app.close(&mut close, 10 * S));
    assert!(!app.close(&mut close, 15 * S - 1), "five seconds have not passed since the first request");
    assert!(app.close(&mut close, 15 * S));
    assert_eq!(close.asking(), Some((WINDOW, APP)));
    // Wait keeps the app, and the next close asks again.
    close.wait();
    assert_eq!((close.asking(), close.force_quit(&app.shown(), 16 * S)), (None, None));
    assert!(app.close(&mut close, 17 * S));
    assert_eq!(close.force_quit(&app.shown(), 18 * S), Some(APP));
    assert_eq!(close.asking(), None);
}

#[test]
fn an_app_that_answers_while_the_question_is_open_is_not_killed() {
    let (mut close, mut app) = (Close::for_process(BWM), App { hung: true, ..App::default() });
    app.close(&mut close, 10 * S);
    assert!(app.close(&mut close, 20 * S));
    assert_eq!(close.deadline(), Some(20 * S + S / 2));
    assert!(close.look(&app.shown(), 20 * S + S / 2), "still stuck");
    // It handles its queue between the last look and the press of Force Quit.
    app.hung = false;
    app.close_requested();
    assert_eq!(close.force_quit(&app.shown(), 21 * S), None);
    // Closing an app that has answered withdraws the question about it, though bwm has not looked.
    app.hung = true;
    assert!(!app.close(&mut close, 22 * S));
    assert!(app.close(&mut close, 27 * S));
    app.hung = false;
    app.close_requested();
    app.hung = true;
    assert!(!app.close(&mut close, 27 * S + 1));
    assert_eq!((close.asking(), close.force_quit(&app.shown(), 27 * S + 2)), (None, None));
    // The five seconds start again from a request sent after it answered.
    app.hung = false;
    app.close_requested();
    app.hung = true;
    assert!(!app.close(&mut close, 30 * S));
    assert!(app.close(&mut close, 35 * S));
    // An app that has gone takes its question with it.
    close.retain(&[(WINDOW, BWM)]);
    assert_eq!((close.asking(), close.deadline()), (None, None));
    // bwm's own windows only ever get the request.
    for now in [10 * S, 100 * S] {
        assert!(!close.request(9, BWM, Vec::new(), now));
    }
}

#[test]
fn only_force_quit_answers_force_quit() {
    let open = || Question::stuck("Gus Kit", Theme::active());
    let q = open();
    assert_eq!(q.dialog().title(), "Gus Kit is not responding");
    // Return, Escape, and Space on the button first focused mean Wait.
    for key in [Key::Enter, Key::Escape, Key::Space] {
        assert_eq!(open().key(&KeyInput::new(key)), Some(DISMISS), "{key:?}");
    }
    // Its buttons lie inside the window the question fills, and a click answers.
    let (w, h) = q.size();
    for id in [DISMISS, FORCE_QUIT] {
        let mut q = open();
        let r = q.dialog().button_rect(id).unwrap();
        assert!(r.x > 0 && r.y > 0 && r.x + r.w < w as i32 && r.y + r.h < h as i32, "{r:?} in {w}x{h}");
        let (x, y) = (r.x + r.w / 2, r.y + r.h / 2);
        assert_eq!(q.pointer(x, y, true, false), None);
        assert_eq!(q.pointer(x, y, false, true), Some(id));
        // A press that was cancelled does not answer on a later release over the button.
        let mut q = open();
        q.pointer(x, y, true, false);
        q.cancel();
        assert_eq!(q.pointer(x, y, false, true), None);
    }
}

/// #4443: a long path used to run past the window's edge, and no key closed it.
#[test]
fn the_dialog_about_a_failed_launch_is_as_large_as_its_text_and_closes_by_key() {
    let open = |reason: &str| Question::failed("viewer", reason, Theme::active());
    let short = open("There is no program at /bin/viewer.");
    assert_eq!(short.dialog().title(), "Can\u{2019}t open viewer");
    let long = open(&format!("There is no program at /home/{}/viewer.", "a-long-folder-name/".repeat(20)));
    let (short_size, long_size) = (short.size(), long.size());
    assert!(long_size.1 > short_size.1, "a long path takes more lines: {short_size:?} {long_size:?}");
    let widest = Theme::active().dialog.width as u32;
    assert!(short_size.0 <= widest && long_size.0 <= widest, "{short_size:?} {long_size:?} {widest}");
    for key in [Key::Enter, Key::Escape, Key::Space] {
        assert_eq!(open("It ended.").key(&KeyInput::new(key)), Some(DISMISS), "{key:?}");
    }
}
