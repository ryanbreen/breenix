//! Compares a case's text with the one that Linux gave to the same code.
use breenix_suite::suite::{fail, CaseResult};

/// `linux` holds `== NAME` and the lines of each case. `ours` has the lines where Breenix answers otherwise, as its
/// documents say: the line of Linux, and ours.
pub fn compare(linux: &str, name: &str, text: &str, ours: &[(&str, &str)]) -> CaseResult {
    let start = format!("== {name}");
    let mut expected = linux.lines().skip_while(|line| *line != start).skip(1).take_while(|line| !line.starts_with("== "));
    let mut got = text.lines();
    let mut number = 1;
    loop {
        let want = expected.next().map(|line| ours.iter().find(|(linux, _)| *linux == line).map_or(line, |&(_, ours)| ours));
        match (want, got.next()) {
            (None, None) if number > 1 => return Ok(()),
            (want, have) if want == have && want.is_some() => number += 1,
            (want, have) => return fail(&format!("line {number}: {have:?}, expected {want:?}")),
        }
    }
}
