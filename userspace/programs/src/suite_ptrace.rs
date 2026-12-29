//! ptrace(2) cases for the users suite (K54, `docs/users/ptrace.md`): each runs one of
//! `ptrace_cases`, and passes when its text is the one that Linux gave to the same code.
use breenix_suite::suite::{fail, CaseResult};

#[path = "ptrace_cases.rs"]
mod cases;
#[path = "linux_text.rs"]
mod linux_text;
pub(super) use cases::set_user_id_program;

/// What Linux 7.0 (arm64) answered: `== NAME`, and the lines of that case.
const EXPECTED: &str = include_str!("ptrace_cases.txt");

/// Where Breenix answers otherwise, as docs/users/ptrace.md says: the line of Linux, and ours. Linux leaves a
/// thread asleep that waits for a tracee when another thread lets that go or ends, or when an exec takes the number
/// that it waits for, and nothing is left for it to wait for.
const OURS: &[(&str, &str)] = &[
    ("let go: still waits", "let go: ECHILD"),
    ("the thread's number: still waits", "the thread's number: ECHILD"),
    ("it runs on: still waits", "it runs on: ECHILD"),
    ("both end: still waits", "both end: each wait ended"),
];

pub(super) fn run(name: &str) -> CaseResult {
    let Some((_, case)) = cases::CASES.iter().find(|(known, _)| *known == name) else {
        return fail("no such case");
    };
    linux_text::compare(EXPECTED, name, &case(), OURS)
}
