//! User and PID namespaces for the users suite: `user_ns_cases` and `pid_ns_cases` write what the kernel answers, as
//! root and as an ordinary user, and a case passes when each text is the one that Linux gave to the same code.
use breenix_suite::suite::{fail, CaseError, CaseResult};

#[path = "linux_text.rs"]
mod linux_text;
#[path = "ns_cases.rs"]
mod ns;
#[path = "pid_ns_cases.rs"]
mod pid;
#[path = "user_ns_cases.rs"]
mod user;

/// What Linux 7.0 (arm64) answered, in a container where every port is open to everyone, as
/// `net.ipv4.ip_unprivileged_port_start` allows: `== NAME`, and the lines of that case. The user of a signal's sender
/// is its true one here, and there the number that the sender's own namespace has for it. A mount of `/proc`, `/sys`,
/// or `/dev` cannot become read-only here.
const OURS: &[(&str, &str)] = &[
    ("port 80 0", "port 80 EACCES"),
    ("outside: 10 code 0 uid 65534", "outside: 10 code 0 uid 0"),
    (
        "its /proc too true, not read-only []",
        "its /proc too true, not read-only [\"/newroot/dev EINVAL\", \"/newroot/dev/pts EINVAL\", \"/newroot/proc EINVAL\", \"/newroot/sys EINVAL\"]",
    ),
];

/// Every case of `cases`: one that differs from `linux` is named, with its first line that does.
fn all(cases: &[ns::Case], linux: &str) -> CaseResult {
    let mut wrong = Vec::new();
    for &(name, ..) in cases {
        let text = ns::text(cases, Some(name));
        let lines = text.split_once('\n').map_or("", |(_, lines)| lines);
        if let Err(CaseError::Fail(message) | CaseError::Skip(message)) = linux_text::compare(linux, name, lines, OURS) {
            wrong.push(format!("{name}: {message}"));
        }
    }
    if wrong.is_empty() { Ok(()) } else { fail(&wrong.join("; ")) }
}

pub(super) fn users() -> CaseResult {
    all(user::CASES, include_str!("user_ns_cases.txt"))
}

pub(super) fn processes() -> CaseResult {
    all(pid::CASES, include_str!("pid_ns_cases.txt"))
}

/// Run as one of the programs that the cases start, and end; return when the arguments name none.
pub(super) fn run_program(args: impl Iterator<Item = String>) {
    if let Some(text) = program(args) {
        print!("{text}");
        std::process::exit(0);
    }
}

/// The cases start this program to see whom a program runs as, and `--namespaces KIND [CASE]` writes the text that is
/// compared with Linux's. None for any other argument.
fn program(mut args: impl Iterator<Item = String>) -> Option<String> {
    let first = args.next()?;
    if first == user::SHOW {
        return Some(user::shown() + "\n");
    }
    if first == pid::PID_SHOW {
        return Some(pid::shown() + "\n");
    }
    if first == pid::PID_ENDS {
        return Some(String::new());
    }
    if first != "--namespaces" {
        return None;
    }
    let cases = if args.next().as_deref() == Some("pid") { pid::CASES } else { user::CASES };
    Some(ns::text(cases, args.next().as_deref()))
}
