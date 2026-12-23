//! When closing an app's window may offer to force it to quit (ruling DEV-658).
//!
//! A close sends the app a close request and no signal. An app is stuck when it has left a request
//! unanswered for `STUCK_NS`; a further close then asks whether to force it to quit, and only that
//! answer kills. What an app has handled is read from the window protocol: a new frame, or a later
//! event serial in its newest commit's metadata. An app with its own question open still publishes
//! what it handles, so it is answering however long that question stays open.

/// How long a request goes unanswered before its app is stuck.
const STUCK_NS: u64 = 5_000_000_000;
/// How often the app is looked at while the question is open, to withdraw it if the app answers.
const LOOK_NS: u64 = 500_000_000;

/// What one of an app's windows shows it has done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Shown {
    pub(super) window: u64,
    /// The newest frame.
    pub(super) commit: u64,
    /// The last event serial the app has handled.
    pub(super) handled: u64,
}

/// The oldest close request an app has not answered.
struct Request {
    owner: u32,
    sent: u64,
    /// What the app's windows showed when it was sent.
    shown: Vec<Shown>,
}

/// The question being asked.
struct Question {
    window: u64,
    owner: u32,
    look: u64,
}

/// The apps asked to close and the question about a stuck one, timed by the caller's UI clock.
pub(super) struct Close {
    own: u32,
    requests: Vec<Request>,
    question: Option<Question>,
}

impl Close {
    /// bwm's own windows, whose owner is `own`, get requests and no question.
    pub(super) fn for_process(own: u32) -> Self {
        Self { own, requests: Vec::new(), question: None }
    }

    /// `window` was asked to close, and its owner's windows show `shown`. Whether the owner is
    /// stuck, so that the caller asks about it.
    pub(super) fn request(&mut self, window: u64, owner: u32, shown: Vec<Shown>, now: u64) -> bool {
        if owner == 0 || owner == self.own {
            return false;
        }
        match self.requests.iter_mut().find(|r| r.owner == owner) {
            Some(request) if request.shown == shown => {
                if now.saturating_sub(request.sent) < STUCK_NS {
                    return false;
                }
                self.question = Some(Question { window, owner, look: now.saturating_add(LOOK_NS) });
                return true;
            }
            Some(request) => {
                // It has answered, so a question about it no longer stands.
                (request.sent, request.shown) = (now, shown);
                self.question = self.question.take().filter(|q| q.owner != owner);
            }
            None => self.requests.push(Request { owner, sent: now, shown }),
        }
        false
    }

    /// The window and owner the question is about.
    pub(super) fn asking(&self) -> Option<(u64, u32)> {
        self.question.as_ref().map(|q| (q.window, q.owner))
    }

    /// Forget owners without a window, and the question about a window that has gone.
    pub(super) fn retain(&mut self, windows: &[(u64, u32)]) {
        self.requests.retain(|r| windows.iter().any(|&(_, owner)| owner == r.owner));
        self.question = self.question.take().filter(|q| windows.contains(&(q.window, q.owner)));
    }

    /// Look at the app the question is about, whose windows show `shown`: the question is
    /// withdrawn when the app has answered. Whether it still stands.
    pub(super) fn look(&mut self, shown: &[Shown], now: u64) -> bool {
        let Some(question) = &mut self.question else { return false };
        question.look = now.saturating_add(LOOK_NS);
        let stuck = self.requests.iter().any(|r| r.owner == question.owner && r.shown == shown);
        if !stuck {
            self.question = None;
        }
        stuck
    }

    /// The answer was Wait.
    pub(super) fn wait(&mut self) {
        self.question = None;
    }

    /// The answer was Force Quit: the process to kill, unless its windows, which show `shown`,
    /// say that it has answered since.
    pub(super) fn force_quit(&mut self, shown: &[Shown], now: u64) -> Option<u32> {
        let owner = self.look(shown, now).then(|| self.asking()).flatten().map(|(_, owner)| owner);
        self.question = None;
        owner
    }

    /// When to look at the app again.
    pub(super) fn deadline(&self) -> Option<u64> {
        self.question.as_ref().map(|q| q.look)
    }
}
