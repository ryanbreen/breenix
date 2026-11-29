//! E1-13, #3371 review Major 8 (DEV-98(2)): exec's point of no return.
//!
//! `kernel/src/syscall/exec_point.rs` orders exec's steps: the room the
//! commit needs is prepared before the other threads are ended, and past
//! that kill no path returns ENOMEM; a refusal there ends the process with
//! SIGKILL, as execve(2) describes for a failure after the point of no
//! return. The kernel's three exec arms run through it
//! (`e1_13_lifecycle.rs` holds them to that). These cases drive it with
//! steps that refuse where each case says.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The kernel's errno values the module reads through `super::errno`.
mod errno {
    pub const EINTR: i32 = 4;
    pub const EAGAIN: i32 = 11;
    pub const ENOMEM: i32 = 12;
}

#[path = "../../../kernel/src/syscall/exec_point.rs"]
mod exec_point;

use exec_point::{Attempt, EndFailure};

const ENOMEM: u64 = errno::ENOMEM as u64;
const EINTR: u64 = errno::EINTR as u64;
const EAGAIN: u64 = errno::EAGAIN as u64;

/// The caller's PID before the kill, and the leader's PID the kill rekeys it to.
const CALLER: u64 = 7;
const LEADER: u64 = 5;

/// exec's prepared room: it records when it is given back.
struct Room(Rc<Cell<bool>>);

impl Drop for Room {
    fn drop(&mut self) {
        self.0.set(true);
    }
}

/// What a run did, step by step.
#[derive(Default)]
struct Log {
    kills: usize,
    ended: Vec<(u64, bool)>,
}

/// Run exec with the preparation `prepare`, the kill results `ends` and
/// the commit results `commits`, one per pass.
fn run(
    prepare: impl FnOnce(u64) -> Result<(), u64>,
    ends: Vec<Result<u64, EndFailure>>,
    commits: Vec<Attempt<u64>>,
) -> (Result<u64, u64>, Log) {
    let log = Rc::new(RefCell::new(Log::default()));
    let returned = Rc::new(Cell::new(false));
    let mut ends = ends.into_iter();
    let mut commits = commits.into_iter();
    let result = exec_point::run(
        CALLER,
        |pid| prepare(pid).map(|()| Room(returned.clone())),
        |_| {
            log.borrow_mut().kills += 1;
            ends.next().expect("a kill result for this pass")
        },
        |_, room: &mut Option<Room>| {
            assert!(room.is_some(), "the commit runs with its prepared room");
            commits.next().expect("a commit result for this pass")
        },
        |pid| log.borrow_mut().ended.push((pid, returned.get())),
    );
    let log = Rc::try_unwrap(log).ok().expect("run keeps no step").into_inner();
    (result, log)
}

/// A refusal at each of the five preparation steps (NullStdio, the old-root
/// room, the ready-queue room, the descriptor-table unshare and the
/// deferred-close room) returns ENOMEM before any thread is ended.
#[test]
fn a_refused_preparation_returns_enomem_with_the_siblings_alive() {
    for refused in 0..5 {
        let steps = Cell::new(0);
        let (result, log) = run(
            |_| {
                for step in 0..5 {
                    if step == refused {
                        return Err(ENOMEM);
                    }
                    steps.set(steps.get() + 1);
                }
                Ok(())
            },
            vec![],
            vec![],
        );
        assert_eq!(result, Err(ENOMEM), "step {refused}");
        assert_eq!(steps.get(), refused, "step {refused}: the later steps ran");
        assert_eq!(log.kills, 0, "step {refused}: a sibling was ended");
        assert!(log.ended.is_empty(), "step {refused}: the process was ended");
    }
}

/// A refusal past the kill ends the process, with the room given back
/// first, and returns no ENOMEM to a caller whose threads are gone.
#[test]
fn a_refusal_past_the_kill_ends_the_process() {
    let (result, log) = run(|_| Ok(()), vec![Ok(LEADER)], vec![Attempt::PastNoReturn]);
    assert_eq!(result, Err(EINTR));
    assert_eq!(log.ended, vec![(LEADER, true)], "the rekeyed process ends, after its room is given back");
}

/// Each ENOMEM after the kill ends the process (4 cases): the wait for the ended
/// threads, a second pass's peer list, and a commit refusal. A refusal on
/// the first pass ends no thread and returns ENOMEM; other errors after the
/// kill are returned as they were.
#[test]
fn no_enomem_returns_after_the_kill() {
    let cases: Vec<(&str, Vec<Result<u64, EndFailure>>, Vec<Attempt<u64>>, Result<u64, u64>, bool)> = vec![
        ("first peer list refused", vec![Err(EndFailure::NothingEnded(ENOMEM))], vec![], Err(ENOMEM), false),
        ("marked first", vec![Err(EndFailure::NothingEnded(EINTR))], vec![], Err(EINTR), false),
        ("wait refused", vec![Err(EndFailure::AfterKill(ENOMEM))], vec![], Err(EINTR), true),
        ("wait interrupted", vec![Err(EndFailure::AfterKill(EINTR))], vec![], Err(EINTR), false),
        (
            "second peer list refused",
            vec![Ok(LEADER), Err(EndFailure::NothingEnded(ENOMEM))],
            vec![Attempt::GroupRunning],
            Err(EINTR),
            true,
        ),
        ("commit refused for memory", vec![Ok(LEADER)], vec![Attempt::Refused(ENOMEM)], Err(EINTR), true),
        // A refusal past the kill ends the process whatever its errno (#3371 second review Major 3).
        ("credentials changed past the kill", vec![Ok(LEADER)], vec![Attempt::Refused(EAGAIN)], Err(EINTR), true),
        ("committed", vec![Ok(LEADER)], vec![Attempt::Committed(0)], Ok(0), false),
        (
            "committed on the second pass",
            vec![Ok(LEADER), Ok(LEADER)],
            vec![Attempt::GroupRunning, Attempt::Committed(0)],
            Ok(0),
            false,
        ),
    ];
    for (label, ends, commits, expected, ends_process) in cases {
        let passes = ends.len();
        let (result, log) = run(|_| Ok(()), ends, commits);
        assert_eq!(result, expected, "{label}");
        assert_eq!(log.kills, passes, "{label}");
        assert_eq!(!log.ended.is_empty(), ends_process, "{label}: ended {:?}", log.ended);
        assert!(log.ended.iter().all(|&(_, returned)| returned), "{label}: ended before its room was given back");
        if ends_process {
            assert_ne!(result, Err(ENOMEM), "{label}");
        }
    }
}

/// #3371 second review, Major 2: the other threads are told to end once. A
/// commit that finds one still running waits again and asks for no second
/// peer list, whose refusal past the kill would end the process.
#[test]
fn a_second_pass_asks_for_no_second_peer_list() {
    let (result, log) = run(|_| Ok(()), vec![Ok(LEADER), Ok(LEADER)], vec![Attempt::GroupRunning, Attempt::Committed(0)]);
    assert_eq!(result, Ok(0));
    assert_eq!(log.kills, 1, "the second pass asked for the peer list again");
}
