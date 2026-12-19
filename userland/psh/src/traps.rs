//! Signals and traps, POSIX.1-2024 XCU 2.12 and the `trap` built-in.
use crate::{
    ast::Bytes,
    builtins::{failed, letters, usage, write_out},
    input::{Host, Input},
    quote,
    shell::{Flow, Shell, Unwind},
};
use bu_diag::TROUBLE;
use bu_sys::{
    handlers::caught,
    signal::{
        self, kill, sigaction, signame, Sigaction, Signal, SignalSet, SIGABRT, SIGALRM, SIGCHLD,
        SIGHUP, SIGINT, SIGIO, SIGKILL, SIGPIPE, SIGQUIT, SIGSTOP, SIGTERM, SIGTSTP, SIGTTIN,
        SIGTTOU, SIGUSR1, SIGUSR2, SIG_IGN,
    },
};
use std::{borrow::Cow, collections::BTreeMap, ops::RangeInclusive};

/// The condition `EXIT` in the place of a signal number.
const EXIT: i32 = 0;
const SIGNALS: RangeInclusive<i32> = 1..=64;

/// These end a shell. One with an action for EXIT runs it first.
const FATAL: [i32; 8] = [
    SIGHUP, SIGINT, SIGQUIT, SIGPIPE, SIGALRM, SIGTERM, SIGUSR1, SIGUSR2,
];

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Default,
    Ignore,
    Catch,
}

#[derive(Clone, Copy, Default)]
struct State {
    /// Whether the shell started with the signal ignored, once that matters.
    ignored: Option<bool>,
    /// What the shell made of it, if that is not what it started with.
    now: Option<Action>,
    /// How often it was caught when the shell last looked.
    seen: u32,
    /// An asynchronous list without job control ignores the keyboard.
    muted: bool,
}

/// The kind of session, which decides what the untrapped signals do.
#[derive(Clone, Copy, Default, PartialEq)]
pub struct Session {
    pub interactive: bool,
    pub control: bool,
}

pub struct Traps {
    /// What to run for each condition. Empty text ignores the signal.
    actions: BTreeMap<i32, Bytes>,
    /// What a subshell lists until it sets a trap of its own.
    inherited: Option<BTreeMap<i32, Bytes>>,
    states: [State; 65],
    session: Session,
    /// A script cannot trap what it started with ignored.
    pub locked: bool,
    /// Whether the end of a child interrupts a wait.
    children: bool,
    /// Whether another program is about to take the place of the shell.
    leaving: bool,
    /// The signals with a handler, in two forms.
    numbers: Vec<i32>,
    set: SignalSet,
    /// Whether the action for EXIT has started.
    exiting: bool,
    /// Whether a signal that ends the shell waits, as with an action for EXIT.
    held: bool,
}

/// The name of a condition without its prefix. A real-time signal is named
/// from the nearer end of their range, and a signal without a name is its number.
pub fn name(number: i32) -> Cow<'static, str> {
    let range = signal::real_time();
    let (first, last) = (*range.start(), *range.end());
    if number == EXIT {
        return "EXIT".into();
    }
    if range.contains(&number) {
        return match (number - first, last - number) {
            (0, _) => "RTMIN".into(),
            (_, 0) => "RTMAX".into(),
            (up, _) if up <= (last - first) / 2 => format!("RTMIN+{up}").into(),
            (_, down) => format!("RTMAX-{down}").into(),
        };
    }
    let name = signame(number);
    if name.ends_with("UNKNOWN") {
        return number.to_string().into();
    }
    name.strip_prefix("SIG").unwrap_or(name).into()
}

/// The signals that have names here, in order.
pub fn named() -> impl Iterator<Item = i32> {
    let range = signal::real_time();
    SIGNALS.filter(move |&n| {
        range.contains(&n) || Signal::from_number(n).is_some() && !signame(n).ends_with("UNKNOWN")
    })
}

/// A real-time signal from its distance to either end of their range.
fn real_time(name: &[u8]) -> Option<i32> {
    let range = signal::real_time();
    let (base, sign, distance) = match (name.strip_prefix(b"RTMIN"), name.strip_prefix(b"RTMAX")) {
        (Some(rest), _) => (*range.start(), b'+', rest),
        (_, Some(rest)) => (*range.end(), b'-', rest),
        _ => return None,
    };
    let distance = match distance.split_first() {
        None => 0,
        Some((&first, digits)) if first == sign && digits.iter().all(u8::is_ascii_digit) => {
            std::str::from_utf8(digits).ok()?.parse().ok()?
        }
        Some(_) => return None,
    };
    let number = if sign == b'+' {
        base.checked_add(distance)?
    } else {
        base.checked_sub(distance)?
    };
    range.contains(&number).then_some(number)
}

/// Whether the C library keeps the signal for itself. The kernel refuses an
/// action for SIGKILL and SIGSTOP too, but to set one here is not an error.
fn reserved(number: i32) -> bool {
    let mut action = Sigaction::default_action();
    !matches!(number, EXIT | SIGKILL | SIGSTOP)
        && sigaction(number, None, Some(&mut action)).is_err()
}

/// A condition from its number or name. The prefix and the case do not
/// matter, which POSIX allows.
pub fn parse(word: &[u8]) -> Option<i32> {
    if !word.is_empty() && word.iter().all(u8::is_ascii_digit) {
        let number = std::str::from_utf8(word).ok()?.parse().ok()?;
        let known = number == EXIT || Signal::from_number(number).is_some();
        return known.then_some(number);
    }
    let upper = word.to_ascii_uppercase();
    match upper.strip_prefix(b"SIG").unwrap_or(&upper) {
        b"EXIT" if upper == b"EXIT" => Some(EXIT),
        b"CLD" => Some(SIGCHLD),
        b"IOT" => Some(SIGABRT),
        b"IO" | b"POLL" => Some(SIGIO),
        short => real_time(short).or_else(|| named().find(|&n| name(n).as_bytes() == short)),
    }
}

impl Default for Traps {
    fn default() -> Self {
        Self {
            actions: BTreeMap::new(),
            inherited: None,
            states: [State::default(); 65],
            session: Session::default(),
            locked: true,
            children: false,
            leaving: false,
            numbers: Vec::new(),
            set: SignalSet::default(),
            exiting: false,
            held: false,
        }
    }
}

impl Traps {
    /// Whether this process must live until its commands end, to run an
    /// action.
    pub fn any(&self) -> bool {
        self.actions.values().any(|action| !action.is_empty())
    }

    /// The signals that have a handler.
    pub fn handled(&self) -> SignalSet {
        self.set
    }
    pub fn handles_any(&self) -> bool {
        !self.numbers.is_empty()
    }

    fn starts_ignored(&mut self, number: i32) -> bool {
        let state = &mut self.states[number as usize];
        *state.ignored.get_or_insert_with(|| {
            let mut action = Sigaction::default_action();
            sigaction(number, None, Some(&mut action)).is_ok() && action.handler == SIG_IGN
        })
    }

    fn wanted(&mut self, number: i32) -> Action {
        match self.actions.get(&number) {
            Some(action) if !action.is_empty() => return Action::Catch,
            // A shell that ignored this one could not wait for its children.
            Some(_) if number != SIGCHLD || self.leaving => return Action::Ignore,
            _ => {}
        }
        let Session {
            interactive,
            control,
        } = self.session;
        match number {
            SIGINT | SIGHUP if interactive => Action::Catch,
            SIGQUIT | SIGTERM if interactive => Action::Ignore,
            SIGTSTP | SIGTTIN | SIGTTOU if interactive && control => Action::Ignore,
            SIGCHLD if self.children => Action::Catch,
            _ if self.states[number as usize].muted || self.starts_ignored(number) => {
                Action::Ignore
            }
            _ if FATAL.contains(&number) && (self.held || self.actions.contains_key(&EXIT)) => {
                Action::Catch
            }
            _ => Action::Default,
        }
    }

    /// Give a signal the action it should have now.
    fn apply(&mut self, number: i32) {
        let first = if self.starts_ignored(number) {
            Action::Ignore
        } else {
            Action::Default
        };
        let wanted = self.wanted(number);
        let state = &mut self.states[number as usize];
        if state.now.unwrap_or(first) == wanted {
            return;
        }
        let action = match wanted {
            Action::Default => Sigaction::default_action(),
            Action::Ignore => Sigaction::ignore(),
            Action::Catch => Sigaction::counted(),
        };
        if state.now != Some(Action::Catch) {
            state.seen = caught(number);
        }
        // The system refuses to change KILL and STOP, which keep their
        // default.
        if sigaction(number, Some(&action), None).is_err() {
            return;
        }
        state.now = Some(wanted);
        self.numbers = SIGNALS
            .filter(|&n| self.states[n as usize].now == Some(Action::Catch))
            .collect();
        self.set = SignalSet::default();
        for signal in self.numbers.iter().filter_map(|&n| Signal::from_number(n)) {
            self.set.insert(signal);
        }
    }

    fn apply_to(&mut self, numbers: impl IntoIterator<Item = i32>) {
        for number in numbers {
            self.apply(number);
        }
    }

    /// Change what the untrapped signals do, and return what they did.
    pub fn enter(&mut self, session: Session) -> Session {
        let old = std::mem::replace(&mut self.session, session);
        if old != session {
            self.apply_to([SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGTSTP, SIGTTIN, SIGTTOU]);
        }
        old
    }

    /// Let the signals that end the shell wait for `let_go`.
    pub fn hold(&mut self) {
        self.held = true;
        self.apply_to(FATAL);
    }

    /// The opposite of `hold`. Returns a signal that came and ends the shell.
    pub fn let_go(&mut self) -> Option<i32> {
        let came: Vec<_> = self.pending().collect();
        self.held = false;
        self.apply_to(FATAL);
        let ends = |&number: &i32| self.states[number as usize].now == Some(Action::Default);
        came.into_iter().find(ends)
    }

    /// Let the end of a child interrupt a wait from now on.
    pub fn watch_children(&mut self) {
        if !self.children {
            self.children = true;
            self.apply(SIGCHLD);
        }
    }

    /// Pass an ignored SIGCHLD on to the program that takes the shell's
    /// place, or take it back after that failed.
    pub fn leave(&mut self, leaving: bool) {
        if self.actions.contains_key(&SIGCHLD) {
            self.leaving = leaving;
            self.apply(SIGCHLD);
        }
    }

    /// Become a subshell's traps. With `muted`, the keyboard does not reach
    /// it.
    pub fn enter_child(&mut self, muted: bool) {
        let own = std::mem::take(&mut self.actions);
        let ignored = own.iter().filter(|(_, action)| action.is_empty());
        self.actions = ignored.map(|(&n, _)| (n, Bytes::new())).collect();
        self.inherited = Some(own);
        self.session = Session::default();
        self.children = false;
        self.exiting = false;
        if muted {
            for number in [SIGINT, SIGQUIT] {
                self.states[number as usize].muted = true;
                self.apply(number);
            }
        }
        self.apply_to(
            SIGNALS
                .filter(|&n| self.states[n as usize].now.is_some())
                .collect::<Vec<_>>(),
        );
    }

    /// Begin a subshell that this process runs in its own place. It has no
    /// actions to reset then, only signals that it ignores.
    pub fn nest(&mut self) {
        self.inherited = Some(self.actions.clone());
    }

    /// Set the action of a condition, or go back to the default without one.
    fn set(&mut self, number: i32, action: Option<&[u8]>) {
        self.inherited = None;
        if number != EXIT && self.locked && self.starts_ignored(number) {
            return;
        }
        match action {
            Some(action) => self.actions.insert(number, action.to_vec()),
            None => self.actions.remove(&number),
        };
        if number == EXIT {
            self.apply_to(FATAL);
        } else {
            self.states[number as usize].muted = false;
            self.apply(number);
        }
    }

    /// Whether a signal now does something else than at the start.
    pub fn changed(&self, number: i32) -> bool {
        self.states[number as usize].now.is_some()
    }

    /// Apply an action again, after a command of ours chose one for itself.
    pub fn reset(&mut self, number: i32) {
        if self.states[number as usize].now.take().is_some() {
            self.apply(number);
        }
    }

    fn pending(&self) -> impl Iterator<Item = i32> + '_ {
        self.numbers
            .iter()
            .copied()
            .filter(|&number| caught(number) != self.states[number as usize].seen)
    }

    /// The next signal that was caught and not yet acted on.
    fn take(&mut self) -> Option<i32> {
        let number = self.pending().next()?;
        self.states[number as usize].seen = caught(number);
        Some(number)
    }

    /// Forget an interrupt that was for the command that just ended.
    pub fn forget_interrupt(&mut self) {
        if !self.actions.contains_key(&SIGINT) {
            self.states[SIGINT as usize].seen = caught(SIGINT);
        }
    }

    pub fn traps_interrupt(&self) -> bool {
        self.actions.contains_key(&SIGINT)
    }

    /// A signal that ends the shell while a command runs. The keyboard's
    /// signals reach the command too, so they wait for it.
    pub fn ending(&self) -> Option<i32> {
        self.pending().find(|number| {
            !self.actions.contains_key(number) && ![SIGCHLD, SIGINT, SIGQUIT].contains(number)
        })
    }

    /// A signal that interrupts `read` and the reading of commands.
    pub fn interrupting(&self) -> Option<i32> {
        self.pending().find(|&number| number != SIGCHLD)
    }

    /// A signal that interrupts `wait`. The end of a child does so only with
    /// an action of its own.
    pub fn ending_wait(&self) -> Option<i32> {
        let action = self.actions.get(&SIGCHLD);
        let trapped = action.is_some_and(|action| !action.is_empty());
        self.pending().find(|&number| number != SIGCHLD || trapped)
    }

    /// The conditions to list, with their actions.
    fn listed(&mut self) -> BTreeMap<i32, Bytes> {
        let mut list = self.inherited.as_ref().unwrap_or(&self.actions).clone();
        for number in named().collect::<Vec<_>>() {
            if self.locked && self.starts_ignored(number) {
                list.entry(number).or_default();
            }
        }
        list
    }
}

impl Shell {
    /// Act on the signals that were caught. `$?` stays as it is.
    pub fn run_traps(&mut self) -> Flow {
        // One that does not fit on the stack waits for an outer command.
        while !self.deep() {
            let Some(number) = self.traps.take() else {
                break;
            };
            let action = self.traps.actions.get(&number);
            if let Some(action) = action.filter(|action| !action.is_empty()).cloned() {
                self.run_action(action)?;
                continue;
            }
            match number {
                SIGCHLD => {}
                SIGINT if self.interactive => {
                    self.error_text(b"\n");
                    self.status = 128 + SIGINT;
                    return Err(Unwind::Interrupt);
                }
                number => self.die(number),
            }
        }
        Ok(())
    }

    fn run_action(&mut self, action: Bytes) -> Flow {
        let (status, line) = (self.status, self.line);
        let outer = self.trapped.replace((status, self.returns));
        // `set -e` also ends an action that interrupted a condition.
        let guarded = std::mem::take(&mut self.guarded);
        let result = self.run(&mut Input::text(action, 1), "trap");
        self.guarded = guarded;
        self.trapped = outer;
        self.line = line;
        match result {
            // An error of the action's syntax is written, and no more.
            Ok(()) | Err(Unwind::Abort) => {
                self.status = status;
                Ok(())
            }
            result => result,
        }
    }

    /// Run the action for EXIT once, before the process ends.
    pub fn run_exit_trap(&mut self) {
        // A signal, or a new action that the old one sets, does not run one
        // again.
        if std::mem::replace(&mut self.traps.exiting, true) {
            return;
        }
        let Some(action) = self.traps.actions.get(&EXIT).cloned() else {
            return;
        };
        self.loops = 0;
        self.returns = 0;
        self.guarded = false;
        let status = self.status;
        self.trapped = Some((status, 0));
        let result = self.run(&mut Input::text(action, 1), "exit trap");
        if !matches!(result, Err(Unwind::Exit | Unwind::Fatal)) {
            self.status = status;
        }
    }

    /// End as the signal would have ended the shell.
    pub fn die(&mut self, number: i32) -> ! {
        self.run_exit_trap();
        if number == SIGHUP {
            self.hang_up();
        }
        self.release_terminal();
        let _ = sigaction(number, Some(&Sigaction::default_action()), None);
        let _ = kill(std::process::id() as i32, number);
        // The signal is blocked, from before the shell started.
        std::process::exit(128 + number)
    }
}

/// The `trap` built-in.
pub fn trap(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    const SYNOPSIS: &str = "[-p] [[action] condition ...]";
    let Ok((letters, words)) = letters(shell, args, b"p", SYNOPSIS) else {
        return Err(failed(shell, TROUBLE));
    };
    let invalid = |shell: &Shell, word: &[u8]| {
        shell.error(&[b"trap: ", word, b": invalid signal specification"].concat());
    };
    let show = |number: i32, action: Option<&Bytes>| {
        let action = action.map_or(b"-".to_vec(), |action| quote::single(action));
        [
            b"trap -- ",
            &action[..],
            b" ",
            name(number).as_bytes(),
            b"\n",
        ]
        .concat()
    };
    if words.is_empty() {
        let mut list = shell.traps.listed();
        let mut text = Vec::new();
        // With -p, also what is in its default state. KILL and STOP
        // cannot leave it, so they are not listed.
        for number in std::iter::once(EXIT).chain(named()) {
            let action = list.remove(&number);
            if action.is_some() || !letters.is_empty() && ![SIGKILL, SIGSTOP].contains(&number) {
                text.extend(show(number, action.as_ref()));
            }
        }
        return write_out(shell, b"trap", &text);
    }
    if !letters.is_empty() {
        let list = shell.traps.listed();
        let mut status = 0;
        for word in words {
            match parse(word) {
                Some(number) => {
                    let line = show(number, list.get(&number));
                    status = write_out(shell, b"trap", &line)?.max(status);
                }
                None => {
                    invalid(shell, word);
                    status = 1;
                }
            }
        }
        return Ok(status);
    }
    // A number in the place of the action is a condition to reset. So is a
    // single operand that names one.
    let resets = words[0].iter().all(u8::is_ascii_digit) && !words[0].is_empty()
        || words.len() == 1 && parse(&words[0]).is_some();
    let (action, conditions) = if resets {
        (None, words)
    } else {
        (Some(&words[0][..]).filter(|a| *a != b"-"), &words[1..])
    };
    if conditions.is_empty() {
        usage(shell, "trap", SYNOPSIS);
        return Err(failed(shell, TROUBLE));
    }
    let mut status = 0;
    for word in conditions {
        match parse(word) {
            Some(number) if action.is_some() && reserved(number) => {
                shell.error_about(&[b"trap: ", &word[..]].concat(), "cannot be trapped");
                status = 1;
            }
            Some(number) => shell.traps.set(number, action),
            None => {
                invalid(shell, word);
                status = 1;
            }
        }
    }
    Ok(status)
}
