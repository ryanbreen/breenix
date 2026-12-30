//! ptrace(2) cases for the users suite (K54, `docs/users/ptrace.md`): each runs one of
//! `ptrace_cases` or `debug_cases`, and passes when its text is the one that Linux gave to the same code.
use breenix_suite::suite::{fail, CaseResult};

#[path = "ptrace_cases.rs"]
mod cases;
#[path = "linux_text.rs"]
mod linux_text;
pub(super) use cases::set_user_id_program;

/// What Linux 7.0 (arm64) answered: `== NAME`, and the lines of that case.
const EXPECTED: &str = include_str!("ptrace_cases.txt");
/// What Linux answered on this architecture: 7.0 on arm64, and 6.8 on x86-64.
const DEBUGGED: &str = if cfg!(target_arch = "x86_64") {
    include_str!("debug_cases.x86_64.txt")
} else {
    include_str!("debug_cases.txt")
};

/// Where Breenix answers otherwise, as docs/users/ptrace.md says: the line of Linux, and ours. Linux leaves a
/// thread asleep that waits for a tracee when another thread lets that go or ends, or when an exec takes the number
/// that it waits for, and nothing is left for it to wait for. It also leaves a step that a tracer asked for on a
/// program when that tracer ends, and on arm64 a watched address at a detach, and the program dies of SIGTRAP. And Linux 7.0
/// does not tell of a first thread's end while the others live, by a PIDFD_THREAD descriptor, as pidfd_open(2) has it.
const OURS: &[(&str, &str)] = &[
    ("let go: still waits", "let go: ECHILD"),
    ("the thread's number: still waits", "the thread's number: ECHILD"),
    ("it runs on: still waits", "it runs on: ECHILD"),
    ("both end: still waits", "both end: each wait ended"),
    ("the program: killed TRAP", "the program: exited 5"),
    ("let go, it killed TRAP", "let go, it exited 0"),
    ("once it has ended [0, 0, 0]", "once it has ended [0, 1, 0]"),
];

pub(super) fn run(name: &str) -> CaseResult {
    one_of(cases::CASES, EXPECTED, name)
}

/// A case of `debug_cases`.
pub(super) fn debug(name: &str) -> CaseResult {
    #[cfg(target_arch = "x86_64")]
    if name == "watch-each" {
        if let Err(wrong) = cases::debug::traps_at_entry() {
            return fail(&format!("a trap at the kernel's entry: {wrong}"));
        }
    }
    one_of(cases::debug::CASES, DEBUGGED, name)
}

fn one_of(cases: &[cases::Case], expected: &str, name: &str) -> CaseResult {
    let Some((_, case)) = cases.iter().find(|(known, _)| *known == name) else {
        return fail("no such case");
    };
    linux_text::compare(expected, name, &case(), OURS)
}
