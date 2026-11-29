//! E1-13, #3371 review Major 8 (DEV-98(2)) and second review Majors 2, 3
//! and 7: exec's point of no return.
//!
//! `kernel/src/syscall/exec_point.rs` orders exec's steps: the room the
//! commit needs is prepared and then checked again at the kill, past the
//! kill exec only waits for the ended threads and commits, and a refused
//! commit ends the process with SIGKILL, as execve(2) describes for a failure
//! after the point of no return. The kernel's three exec arms run through
//! it (`e1_13_lifecycle.rs` holds them to that). These cases drive it with a
//! room made of real allocations through an allocator that refuses the Nth
//! one, and count the bytes the room still holds when the process ends.
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{Cell, RefCell};

/// The kernel's errno values the module reads through `super::errno`.
mod errno {
    pub const EINTR: i32 = 4;
}

#[path = "../../../kernel/src/syscall/exec_point.rs"]
mod exec_point;

use exec_point::Attempt;

const ENOMEM: u64 = 12;
const EINTR: u64 = errno::EINTR as u64;
const EAGAIN: u64 = 11;

/// The caller's PID before the kill, and the leader's PID the wait rekeys it to.
const CALLER: u64 = 7;
const LEADER: u64 = 5;

thread_local! {
    /// Allocations left before the refused one, or no count.
    static REFUSE_AFTER: Cell<Option<usize>> = const { Cell::new(None) };
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    /// Bytes this thread holds while counting (per thread, as tests run in parallel).
    static LIVE: Cell<isize> = const { Cell::new(0) };
}

struct Refusing;

unsafe impl GlobalAlloc for Refusing {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let counting = COUNTING.try_with(Cell::get).unwrap_or(false);
        if counting {
            let refuse = REFUSE_AFTER.with(|left| match left.get() {
                Some(0) => true,
                Some(n) => {
                    left.set(Some(n - 1));
                    false
                }
                None => false,
            });
            if refuse {
                return core::ptr::null_mut();
            }
        }
        let block = unsafe { System.alloc(layout) };
        if counting && !block.is_null() {
            let _ = LIVE.try_with(|live| live.set(live.get() + layout.size() as isize));
        }
        block
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        if COUNTING.try_with(Cell::get).unwrap_or(false) {
            let _ = LIVE.try_with(|live| live.set(live.get() - layout.size() as isize));
        }
        unsafe { System.dealloc(block, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Refusing = Refusing;

/// The steps `hold_exec_room` makes, in its order: NullStdio, the old-root
/// entry, the descriptor-table unshare room, the deferred-close room, the
/// lifetime record, the ready-queue entry and the wait's entry.
const STEPS: usize = 7;

/// exec's room: one real allocation per preparation step, and the
/// descriptor room the kill's recheck grows.
struct Room {
    steps: Vec<Vec<u64>>,
    descriptors: Vec<u64>,
}

fn prepare() -> Result<Room, u64> {
    let mut steps = Vec::new();
    steps.try_reserve_exact(STEPS).map_err(|_| ENOMEM)?;
    for step in 0..STEPS {
        let mut part = Vec::new();
        part.try_reserve_exact(step + 1).map_err(|_| ENOMEM)?;
        steps.push(part);
    }
    Ok(Room { steps, descriptors: Vec::new() })
}

/// What the kill's recheck finds: the room still covers the table, the
/// table grew and the room's growth is refused (ENOMEM), or the
/// credentials changed (EAGAIN).
#[derive(Clone, Copy)]
enum Recheck {
    Holds,
    Grew,
    CredentialsChanged,
}

/// What a run did.
#[derive(Default)]
struct Log {
    kills: usize,
    waits: usize,
    /// The PID the process was ended under, and the bytes held then.
    ended: Option<(u64, isize)>,
    /// The bytes held after `run` returned.
    held_after: isize,
}

/// Run exec under the allocator, with the recheck `recheck`, the wait
/// results `waits` and the commit results `commits`, one per pass.
fn run(
    refuse_after: Option<usize>,
    recheck: Recheck,
    waits: Vec<Result<u64, u64>>,
    commits: Vec<Attempt<u64>>,
) -> (Result<u64, u64>, Log) {
    let log = RefCell::new(Log::default());
    let mut waits = waits.into_iter();
    let mut commits = commits.into_iter();
    LIVE.with(|live| live.set(0));
    REFUSE_AFTER.with(|left| left.set(refuse_after));
    COUNTING.with(|on| on.set(true));
    let result = exec_point::run(
        CALLER,
        |_| prepare(),
        |_, room: &mut Room| {
            log.borrow_mut().kills += 1;
            match recheck {
                Recheck::Holds => Ok(()),
                Recheck::Grew => {
                    // The table outgrew the room, and growing it is refused.
                    REFUSE_AFTER.with(|left| left.set(Some(0)));
                    room.descriptors.try_reserve_exact(64).map_err(|_| ENOMEM)
                }
                Recheck::CredentialsChanged => Err(EAGAIN),
            }
        },
        |_| {
            log.borrow_mut().waits += 1;
            waits.next().expect("a wait result for this pass")
        },
        |_, room: &mut Room| {
            assert_eq!(room.steps.len(), STEPS, "the commit runs with its prepared room");
            commits.next().expect("a commit result for this pass")
        },
        |pid| log.borrow_mut().ended = Some((pid, LIVE.with(Cell::get))),
    );
    let held_after = LIVE.with(Cell::get);
    COUNTING.with(|on| on.set(false));
    REFUSE_AFTER.with(|left| left.set(None));
    let mut log = log.into_inner();
    log.held_after = held_after;
    (result, log)
}

/// A refusal of each allocation the preparation makes, in turn, returns
/// ENOMEM before any thread is told to end, and keeps none of the bytes
/// the earlier steps took.
#[test]
fn each_refused_preparation_returns_enomem_with_the_siblings_alive() {
    let mut refused = 0;
    for n in 0.. {
        let (result, log) = run(Some(n), Recheck::Holds, vec![Ok(LEADER)], vec![Attempt::Committed(0)]);
        if result.is_ok() {
            assert_eq!(log.kills, 1);
            break;
        }
        refused += 1;
        assert_eq!(result, Err(ENOMEM), "refusal {n}");
        assert_eq!(log.kills, 0, "refusal {n}: a sibling was told to end");
        assert!(log.ended.is_none(), "refusal {n}: the process was ended");
        assert_eq!(log.held_after, 0, "refusal {n}: {} bytes kept", log.held_after);
    }
    // The step list, then each of the 7 steps.
    assert_eq!(refused, STEPS + 1, "the sweep refused {refused} allocations");
}

/// The kill checks the room again under the hold that marks the other
/// threads. A table that outgrew the room, with its growth refused, or
/// credentials that changed since the image was prepared, return their
/// errno with no thread ended and the room given back.
#[test]
fn a_refused_recheck_at_the_kill_ends_nothing() {
    for (label, recheck, expected) in [
        ("table grew, growth refused", Recheck::Grew, ENOMEM),
        ("credentials changed", Recheck::CredentialsChanged, EAGAIN),
    ] {
        let (result, log) = run(None, recheck, vec![], vec![]);
        assert_eq!(result, Err(expected), "{label}");
        assert_eq!(log.kills, 1, "{label}");
        assert_eq!(log.waits, 0, "{label}: waited for threads it did not end");
        assert!(log.ended.is_none(), "{label}: the process was ended");
        assert_eq!(log.held_after, 0, "{label}: {} bytes kept", log.held_after);
    }
}

/// Past the kill no path returns ENOMEM or a caught signal's errno: a
/// refused commit, for memory or any other reason, ends the process under
/// its rekeyed PID, after the room is given back, and returns EINTR, which
/// the caller does not see. Only a fatal signal ends the wait, with EINTR;
/// that signal ends the process.
#[test]
fn past_the_kill_a_refusal_ends_the_process() {
    #[allow(clippy::type_complexity)]
    let cases: Vec<(&str, Vec<Result<u64, u64>>, Vec<Attempt<u64>>, Result<u64, u64>, bool)> = vec![
        ("descriptor top-up refused", vec![Ok(LEADER)], vec![Attempt::PastNoReturn], Err(EINTR), true),
        ("commit refused", vec![Ok(LEADER)], vec![Attempt::Refused], Err(EINTR), true),
        ("fatal signal in the wait", vec![Err(EINTR)], vec![], Err(EINTR), false),
        ("committed", vec![Ok(LEADER)], vec![Attempt::Committed(0)], Ok(0), false),
        (
            "committed on the second pass",
            vec![Ok(LEADER), Ok(LEADER)],
            vec![Attempt::GroupRunning, Attempt::Committed(0)],
            Ok(0),
            false,
        ),
        (
            "refused on the second pass",
            vec![Ok(LEADER), Ok(LEADER)],
            vec![Attempt::GroupRunning, Attempt::PastNoReturn],
            Err(EINTR),
            true,
        ),
    ];
    for (label, waits, commits, expected, ends_process) in cases {
        let passes = waits.len();
        let (result, log) = run(None, Recheck::Holds, waits, commits);
        assert_eq!(result, expected, "{label}");
        assert_ne!(result, Err(ENOMEM), "{label}");
        assert_eq!(log.kills, 1, "{label}: the other threads were told to end more than once");
        assert_eq!(log.waits, passes, "{label}");
        match log.ended {
            Some((pid, held)) => {
                assert!(ends_process, "{label}: the process was ended");
                assert_eq!(pid, LEADER, "{label}: ended under the caller's old PID");
                assert_eq!(held, 0, "{label}: ended with {held} bytes of its room held");
            }
            None => assert!(!ends_process, "{label}: the process was not ended"),
        }
        assert_eq!(log.held_after, 0, "{label}: {} bytes kept", log.held_after);
    }
}

/// #3371 second review, Major 2: the other threads are told to end once. A
/// commit that finds one still running waits again and asks for no second
/// peer list, whose refusal past the kill would end the process.
#[test]
fn a_second_pass_asks_for_no_second_peer_list() {
    let (result, log) = run(
        None,
        Recheck::Holds,
        vec![Ok(LEADER), Ok(LEADER)],
        vec![Attempt::GroupRunning, Attempt::Committed(0)],
    );
    assert_eq!(result, Ok(0));
    assert_eq!(log.kills, 1, "the second pass asked for the peer list again");
}
