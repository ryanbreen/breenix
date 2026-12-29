//! clone(2) and clone3(2) cases for the threads suite: each runs one of `clone_cases`, and passes when its text is
//! the one that Linux gave to the same code.
use breenix_suite::suite::{fail, CaseResult};

#[path = "clone_cases.rs"]
mod cases;
#[path = "linux_text.rs"]
mod linux_text;

/// What Linux 7.0 (arm64) answered: `== NAME`, and the lines of that case.
const EXPECTED: &str = include_str!("clone_cases.txt");

/// Breenix has none of membarrier(2)'s commands, and its query says so.
const OURS: &[(&str, &str)] = &[
    ("membarrier has true true true", "membarrier has false false false"),
    ("private before it is registered EPERM", "private before it is registered EINVAL"),
    ("registered 0, private 0", "registered EINVAL, private EINVAL"),
    ("global 0", "global EINVAL"),
];

pub(super) fn run(name: &str) -> CaseResult {
    match cases::CASES.iter().find(|(known, _)| *known == name) {
        Some((_, case)) => linux_text::compare(EXPECTED, name, &case(), OURS),
        None => fail("no such case"),
    }
}
