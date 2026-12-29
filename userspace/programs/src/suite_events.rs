//! The cases of the IPC suite for descriptors that give events, and for memory files: each runs a part of
//! `event_cases`, and passes when its texts are those that Linux gave to the same code.
use breenix_suite::suite::{case_diagnostic, fail, CaseError, CaseResult};

#[path = "event_cases/mod.rs"]
mod cases;
#[path = "linux_text.rs"]
mod linux_text;
pub(super) use cases::nr;

/// What Linux 7.0 (arm64) answered: `== NAME`, and the lines of that case.
const EXPECTED: &str = include_str!("event_cases.txt");

/// The lines where Breenix answers otherwise.
const OURS: &[(&str, &str)] = &[
    // A thread's standard signal and the process's own of the same number are one here.
    (
        "of the thread and of the process: 10:-6 12:-6 10:0 12:0 EAGAIN",
        "of the thread and of the process: 10:0 12:-6 EAGAIN EAGAIN EAGAIN",
    ),
    // A program on a disk that somebody writes is copied and runs (kernel/src/memory/file_map.rs).
    ("one open to write: ETXTBSY", "one open to write: exited 7"),
];

fn part(start: &str) -> CaseResult {
    let mut wrong = Vec::new();
    for (name, case) in cases::CASES.iter().flat_map(|part| part.iter()).filter(|(name, _)| name.starts_with(start)) {
        if let Err(CaseError::Fail(why)) = linux_text::compare(EXPECTED, name, &case(), OURS) {
            case_diagnostic(&format!("{name}: {why}"));
            wrong.push(format!("{name}: {why}"));
        }
    }
    if wrong.is_empty() { Ok(()) } else { fail(wrong.join("; ")) }
}

pub(super) fn timers() -> CaseResult { part("timer-") }
pub(super) fn signals() -> CaseResult { part("signal-") }
pub(super) fn memory() -> CaseResult { part("memory-") }
pub(super) fn small() -> CaseResult { part("small-") }
/// In /tmp, which is on the disk.
pub(super) fn watches() -> CaseResult { part("watch-").and_then(|()| part("extended-")) }
/// In a file system in memory.
pub(super) fn watches_in_memory() -> CaseResult {
    use cases::{errno, nr, path, sc, watches::ROOT};
    let folder = format!("/tmp/event-cases-{}", cases::getpid());
    std::fs::create_dir(&folder).map_err(|error| CaseError::Fail(format!("{folder}: {error}")))?;
    let mounted = sc(nr::MOUNT, &[c"cases".as_ptr() as u64, path(&folder).as_ptr() as u64, c"tmpfs".as_ptr() as u64, 0, 0]);
    let result = if mounted == 0 {
        let _ = ROOT.set(folder.clone());
        let result = part("watch-");
        sc(nr::UMOUNT2, &[path(&folder).as_ptr() as u64, 0]);
        result
    } else {
        fail(format!("mount: {}", errno(mounted)))
    };
    let _ = std::fs::remove_dir(&folder);
    result
}
