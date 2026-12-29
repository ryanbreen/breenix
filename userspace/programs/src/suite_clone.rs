//! clone(2) and clone3(2) cases for the threads suite: each runs one of `clone_cases`, and passes when its text is
//! the one that Linux gave to the same code.
use breenix_suite::suite::{fail, CaseResult};

#[path = "clone_cases.rs"]
mod cases;
#[path = "linux_text.rs"]
mod linux_text;

/// What Linux 7.0 (arm64) answered: `== NAME`, and the lines of that case.
const EXPECTED: &str = include_str!("clone_cases.txt");

/// Breenix has none of membarrier(2)'s commands, and its query says so. When a
/// thread that is not its process's first runs a program, its locks are let go,
/// as set_robust_list(2) says of execve(2). Linux looks for the process's number
/// in them, not the thread's, and leaves them held for good.
const OURS: &[(&str, &str)] = &[
    ("membarrier has true true true", "membarrier has false false false"),
    ("private before it is registered EPERM", "private before it is registered EINVAL"),
    ("registered 0, private 0", "registered EINVAL, private EINVAL"),
    ("global 0", "global EINVAL"),
    (
        "a second thread runs a program: exited 0, held, held waiters, held died, held, held, held",
        "a second thread runs a program: exited 0, free died, free waiters died, free died, free died, held, held",
    ),
];

pub(super) fn run(name: &str) -> CaseResult {
    match cases::CASES.iter().find(|(known, _)| *known == name) {
        Some((_, case)) => linux_text::compare(EXPECTED, name, &case(), OURS),
        None => fail("no such case"),
    }
}
