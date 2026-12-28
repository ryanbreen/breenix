//! Closing a window, whichever control asks (ruling DEV-658 (4)), and the dialog that asks about
//! a stuck app. `close` holds the rule, `question` the dialog, and `panel` its window.
use super::*;
use panel::Panel;
use question::{Question, FORCE_QUIT};

/// The question's window, and the app's name in it.
struct Asked {
    panel: Panel,
    name: String,
}

pub(super) struct Closer {
    close: close::Close,
    asked: Option<Asked>,
}

/// What the windows of `owner` show it has done, read from the kernel now: a window it has just
/// opened counts, though the main loop has not discovered it yet.
fn shown(owner: u32) -> Vec<close::Shown> {
    let mut listed = Vec::new();
    if session::list_windows(&mut listed).is_err() { return Vec::new(); }
    let mut shown: Vec<_> = listed.iter().filter(|w| w.owner_pid == owner).filter_map(|w| {
        let (commit, meta) = libbreenix::window::read_meta(w.id).ok()?;
        Some(close::Shown { window: w.id, commit, handled: meta.processed_serial })
    }).collect();
    shown.sort_by_key(|s| s.window);
    shown
}

/// The app's name in the question: its window's title.
fn name(window: &Window) -> String {
    let title = String::from_utf8_lossy(&window.title[..window.title_len]);
    // A chromeless window's title starts with a mark; a cut one may end inside a character.
    let title = title.trim_start_matches('\x01').trim_end_matches('\u{fffd}').trim();
    if title.is_empty() { "This app".into() } else { title.into() }
}

impl Closer {
    pub(super) fn new() -> Self {
        let own = libbreenix::process::getpid().map_or(0, |pid| pid.raw() as u32);
        Self { close: close::Close::for_process(own), asked: None }
    }

    /// Close `windows[index]`, for the close button and the close hotkey, and for a control added
    /// later. The app gets the request, and closing a stuck one also asks about it.
    pub(super) fn close(&mut self, windows: &[Window], index: usize) {
        let Some(window) = windows.get(index) else { return };
        // Read what it has done before it can answer this request.
        let shown = shown(window.owner_pid);
        let now = libbreenix::ui_clock::now_ns();
        let stuck = self.close.request(window.window_id, window.owner_pid, shown, now);
        send_to(windows, index, Input::Close);
        if stuck {
            // A new window opens in front, with the focus.
            self.asked = None;
            self.ask(name(window), now);
        }
    }

    fn ask(&mut self, name: String, now: u64) {
        match Panel::open(b"Not Responding", |theme| Question::stuck(&name, theme), now) {
            Ok(panel) => self.asked = Some(Asked { panel, name }),
            Err(error) => {
                eprintln!("[bwm] cannot ask about a stuck app: {error}");
                self.close.wait();
            }
        }
    }

    /// Put a question just opened over the window it is about, and return its window, which goes
    /// in front of a stuck chromeless one too.
    pub(super) fn place(&mut self, windows: &mut [Window]) -> Option<u64> {
        let asked = self.asked.as_mut()?;
        let (about, _) = self.close.asking()?;
        let over = windows.iter().find(|w| w.window_id == about)?.frame();
        asked.panel.place(windows, over)
    }

    /// Withdraw the question if its app has answered or gone, and act on its answer.
    pub(super) fn service(&mut self, windows: &[Window]) {
        let now = libbreenix::ui_clock::now_ns();
        self.close.retain(&windows.iter().map(|w| (w.window_id, w.owner_pid)).collect::<Vec<_>>());
        if let Some((_, owner)) = self.close.asking() {
            if self.close.deadline().is_some_and(|at| now >= at) {
                self.close.look(&shown(owner), now);
            }
        }
        let Some((about, owner)) = self.close.asking() else {
            self.asked = None;
            return;
        };
        // The display changed scale: ask again at the new one.
        if let Some(asked) = self.asked.take_if(|a| a.panel.outgrown()) {
            self.ask(asked.name, now);
        }
        let Some(asked) = &mut self.asked else { return };
        match asked.panel.service(now) {
            None => (),
            Some(FORCE_QUIT) => {
                // The window must still be this process's, so that its pid is still the app's.
                let mut listed = Vec::new();
                let owns = session::list_windows(&mut listed).is_ok()
                    && listed.iter().any(|w| w.id == about && w.owner_pid == owner);
                if let Some(pid) = self.close.force_quit(&shown(owner), now).filter(|_| owns) {
                    let _ = signal::kill(pid as i32, signal::SIGKILL);
                }
                self.asked = None;
            }
            Some(_) => {
                self.close.wait();
                self.asked = None;
            }
        }
    }

    pub(super) fn deadline(&self) -> Option<u64> {
        self.close.deadline().into_iter().chain(self.asked.as_ref().and_then(|a| a.panel.deadline())).min()
    }
}
