//! Host tests for the process interfaces of ruling DEV-618 lane (a): the
//! pidfd rules (K47), the acct(5) record (K55), and oom_score_adj (K44).
#![cfg(test)]

#[path = "../../../kernel/src/syscall/errno.rs"]
pub mod errno;
mod syscall {
    pub use crate::errno;
}
#[path = "../../../kernel/src/syscall/pidfd_rules.rs"]
mod pidfd_rules;
#[path = "../../../kernel/src/process/acct_record.rs"]
mod acct_record;
#[path = "../../../kernel/src/process/acct_queue.rs"]
mod acct_queue;
#[allow(dead_code)] // The tests use only `Resident`.
#[path = "../../../kernel/src/task/accounting.rs"]
mod accounting;
#[path = "../../../kernel/src/fs/procfs/oom_score_adj.rs"]
mod oom_score_adj;

use std::cell::RefCell;
use std::rc::Rc;

/// proc_pid_oom_score_adj(5) values as Linux took and refused them.
#[test]
fn k44_oom_score_adj_parses_one_integer_in_range() {
    use oom_score_adj::parse;
    use syscall::errno::EINVAL;
    for (text, value) in [
        (&b"500"[..], 500),
        (b" 200\n", 200),
        (b"+7", 7),
        (b"-1000", -1000),
        (b"1000", 1000),
        (b"7\0xx", 7),
    ] {
        assert_eq!(parse(text), Ok(value), "{text:?}");
    }
    for bad in [&b"1001"[..], b"-1001", b"abc", b"12x", b"", b"\n", b"1 2", b"99999999999"] {
        assert_eq!(parse(bad), Err(EINVAL), "{bad:?}");
    }
}

/// A privileged write sets the floor an unprivileged one may not go below.
#[test]
fn k44_unprivileged_writes_stay_at_or_above_the_privileged_floor() {
    use oom_score_adj::{apply, Adj};
    use syscall::errno::EACCES;
    let start = Adj::default();
    assert_eq!(apply(start, -1, false), Err(EACCES));
    let raised = apply(start, 300, false).unwrap();
    assert_eq!(raised, Adj { value: 300, floor: 0 });
    let set = apply(raised, 250, true).unwrap();
    assert_eq!(set, Adj { value: 250, floor: 250 });
    let up = apply(set, 300, false).unwrap();
    assert_eq!(apply(up, 250, false), Ok(Adj { value: 250, floor: 250 }));
    assert_eq!(apply(up, 100, false), Err(EACCES));
    let low = apply(up, -500, true).unwrap();
    assert_eq!(apply(low, 0, false).and_then(|a| apply(a, -500, false)), Ok(low));
    assert_eq!(apply(low, -600, false), Err(EACCES));
}

/// acct(5) comp_t, decoded as the page gives it.
fn decode(c: u16) -> u64 {
    u64::from(c & 0x1fff) << (3 * u32::from(c >> 13))
}

#[test]
fn k55_comp_t_is_a_13_bit_mantissa_and_base_8_exponent() {
    use acct_record::comp_t;
    for exact in [0, 1, 8191, 8192, 65_528, 1 << 30] {
        assert_eq!(decode(comp_t(exact)), exact, "{exact}");
    }
    assert_eq!(comp_t(8191), 0x1fff);
    assert_eq!(comp_t(8192), 0x2400);
    for value in [8193u64, 100_000, 12_345_678, (1 << 34) + 12_345] {
        let back = decode(comp_t(value));
        // A mantissa past 8191 is shifted to at least 1024: 1/1024 precision.
        assert!(back.abs_diff(value) * 1024 <= value, "{value} -> {back}");
    }
    assert_eq!(comp_t(u64::MAX), 0xffff);
    // The times count clock ticks of sysconf(_SC_CLK_TCK), 100 on Breenix.
    assert_eq!(acct_record::AHZ, 100);
}

/// The 64-byte version 3 layout: each field at its acct(5) offset.
#[test]
fn k55_v3_record_fields_sit_at_their_offsets() {
    use acct_record::*;
    let exit = Exit {
        flags: flags(true, true, 0x8b),
        tty: tty(136, 3),
        status: 0x300,
        uid: 1000,
        gid: 100,
        pid: 42,
        ppid: 7,
        btime: 1_766_000_000,
        etime: 250,
        utime: 12,
        stime: 3,
        mem_kb: 4096,
        minflt: 90,
        majflt: 2,
        comm: comm(b"a-command-name-longer-than-15"),
    };
    let r = encode(&exit);
    let u16_at = |o: usize| u16::from_ne_bytes([r[o], r[o + 1]]);
    let u32_at = |o: usize| u32::from_ne_bytes(r[o..o + 4].try_into().unwrap());
    assert_eq!(r.len(), 64);
    assert_eq!(r[0], AFORK | ASU | AXSIG | ACORE);
    assert_eq!(r[1], 3);
    assert_eq!(u16_at(2), 0x8803);
    assert_eq!(u32_at(4), 0x300);
    assert_eq!([u32_at(8), u32_at(12), u32_at(16), u32_at(20)], [1000, 100, 42, 7]);
    assert_eq!(u32_at(24), 1_766_000_000);
    assert_eq!(f32::from_ne_bytes(r[28..32].try_into().unwrap()), 250.0);
    let counts: Vec<u64> = (0..8).map(|i| decode(u16_at(32 + 2 * i))).collect();
    assert_eq!(counts, [12, 3, 4096, 0, 0, 90, 2, 0]);
    assert_eq!(&r[48..64], b"a-command-name-\0");
    // An exit(3) is no signal death: neither AXSIG nor ACORE.
    assert_eq!(flags(false, false, 3 << 8), 0);
    assert_eq!(flags(false, false, 9), AXSIG);
}

/// A queued exit as the tests see one: its sequence number, which exit it
/// was, and the link to the next.
#[derive(Clone)]
struct Exited(Rc<RefCell<(u64, u64, Option<Exited>)>>);

impl acct_queue::Node for Exited {
    fn seq(&self) -> u64 {
        self.0.borrow().0
    }
    fn take_next(&self) -> Option<Self> {
        self.0.borrow_mut().2.take()
    }
    fn set_next(&self, next: Self) {
        self.0.borrow_mut().2 = Some(next);
    }
}

/// Exit number `n`, as note_exit queues it: whether accounting took it.
fn exit(q: &mut acct_queue::Queue<Exited>, n: u64) -> bool {
    let Some(seq) = q.admit() else {
        return false;
    };
    q.push(Exited(Rc::new(RefCell::new((seq, n, None)))));
    true
}

/// Write the exits numbered below `limit` in queue order, as the writer does.
fn drain(q: &mut acct_queue::Queue<Exited>, limit: u64, file: &mut Vec<u64>) {
    while let Some(node) = q.pop(limit) {
        file.push(node.0.borrow().1);
    }
}

/// DEV-630(2)(b): a burst of 3 * 256 + 7 exits with the writer held off
/// reaches the file whole and in exit order; the old queue kept 256.
#[test]
fn k55_a_burst_past_the_queue_loses_no_record() {
    let mut q = acct_queue::Queue::new();
    q.set_on(true);
    let burst = 3 * 256 + 7;
    for n in 0..burst {
        assert!(exit(&mut q, n));
    }
    let mut file = Vec::new();
    drain(&mut q, u64::MAX, &mut file);
    assert!(!q.waiting());
    // The queue empties and fills again.
    for n in burst..burst + 3 {
        assert!(exit(&mut q, n));
    }
    drain(&mut q, u64::MAX, &mut file);
    assert_eq!(file, (0..burst + 3).collect::<Vec<_>>());
}

/// DEV-630(2)(a): records of exits before acct() switched files go to the
/// old file, those after it to the new one, each file in exit order.
#[test]
fn k55_a_switch_sends_earlier_records_to_the_old_file() {
    let mut q = acct_queue::Queue::new();
    assert!(!exit(&mut q, 99), "an exit while accounting is off");
    q.set_on(true);
    for n in 0..40 {
        assert!(exit(&mut q, n));
    }
    // acct(new): the switch point is taken, and exits continue meanwhile.
    let limit = q.set_on(true);
    for n in 40..50 {
        assert!(exit(&mut q, n));
    }
    let (mut old, mut new) = (Vec::new(), Vec::new());
    drain(&mut q, limit, &mut old);
    assert!(q.reached(limit));
    drain(&mut q, u64::MAX, &mut new);
    assert_eq!(old, (0..40).collect::<Vec<_>>());
    assert_eq!(new, (40..50).collect::<Vec<_>>());
    // acct(NULL): the exits before it are written; a later exit is not taken.
    assert!(exit(&mut q, 50));
    let limit = q.set_on(false);
    assert!(!exit(&mut q, 51));
    drain(&mut q, limit, &mut old);
    assert_eq!(old.last(), Some(&50));
    assert!(!q.waiting());
}

/// DEV-630(2)(c): ac_mem is the resident size averaged over the process's
/// life: pages held times how long, over the elapsed time.
#[test]
fn k55_ac_mem_is_the_average_resident_size() {
    use accounting::Resident;
    let mut rss = Resident::default();
    // 10 pages from 0 ms to 100 ms, then 2 pages until 400 ms.
    for _ in 0..10 {
        rss.add(0);
    }
    for _ in 0..8 {
        rss.remove(100);
    }
    let area = rss.area_at(400);
    assert_eq!(area, 10 * 100 + 2 * 300);
    assert_eq!(rss.peak, 10);
    // 1600 page-ms over 400 ms is 4 pages, 16 KiB; the peak was 40 KiB.
    assert_eq!(acct_record::average_kb(area, 400, 40), 16);
    // A process that ends within the tick it began has only its peak.
    assert_eq!(acct_record::average_kb(0, 0, 40), 40);
}

use syscall::errno::{EAGAIN, EINVAL, ENOENT, EPERM, ESRCH};

/// pidfd_open(2): a positive PID, flags 0 or PIDFD_NONBLOCK, and the leader
/// of a process that has not been reaped.
#[test]
fn k47_pidfd_open_takes_a_living_or_zombie_group_leader() {
    use pidfd_rules::{open_args, open_target, Row, PIDFD_NONBLOCK, PIDFD_THREAD};
    assert_eq!(open_args(0, 0), Err(EINVAL));
    assert_eq!(open_args(-1, 0), Err(EINVAL));
    assert_eq!(open_args(5, 1), Err(EINVAL));
    // O_CLOEXEC is no pidfd_open flag; the descriptor is close-on-exec anyway.
    assert_eq!(open_args(5, 0o2000000), Err(EINVAL));
    assert_eq!(open_args(5, 0), Ok(()));
    assert_eq!(open_args(5, PIDFD_NONBLOCK), Ok(()));
    assert_eq!(PIDFD_NONBLOCK, 0o4000);
    assert_eq!(open_target(5, Row::Gone, false), Err(ESRCH));
    assert_eq!(open_target(5, Row::Present { group: 5 }, false), Ok(()));
    assert_eq!(open_target(6, Row::Present { group: 5 }, false), Err(ENOENT));
    // DEV-630(2)(d): PIDFD_THREAD (O_EXCL) names any thread, leader or not.
    assert_eq!(PIDFD_THREAD, 0o200);
    assert_eq!(open_args(5, PIDFD_THREAD), Ok(()));
    assert_eq!(open_args(5, PIDFD_THREAD | PIDFD_NONBLOCK), Ok(()));
    assert_eq!(open_target(6, Row::Present { group: 5 }, true), Ok(()));
    assert_eq!(open_target(5, Row::Present { group: 5 }, true), Ok(()));
    assert_eq!(open_target(6, Row::Gone, true), Err(ESRCH));
}

/// DEV-630(2)(d): pidfd_send_signal(2)'s scope flags. With 0, a thread
/// pidfd signals its thread and a process pidfd its process; one flag picks
/// the scope; anything else is EINVAL.
#[test]
fn k47_pidfd_send_signal_takes_its_scope_flags() {
    use pidfd_rules::{signal_scope, Scope, PIDFD_SIGNAL_PROCESS_GROUP, PIDFD_SIGNAL_THREAD, PIDFD_SIGNAL_THREAD_GROUP};
    assert_eq!([PIDFD_SIGNAL_THREAD, PIDFD_SIGNAL_THREAD_GROUP, PIDFD_SIGNAL_PROCESS_GROUP], [1, 2, 4]);
    assert_eq!(signal_scope(0, false), Ok(Scope::Process));
    assert_eq!(signal_scope(0, true), Ok(Scope::Thread));
    for thread in [false, true] {
        assert_eq!(signal_scope(PIDFD_SIGNAL_THREAD, thread), Ok(Scope::Thread));
        assert_eq!(signal_scope(PIDFD_SIGNAL_THREAD_GROUP, thread), Ok(Scope::Process));
        assert_eq!(signal_scope(PIDFD_SIGNAL_PROCESS_GROUP, thread), Ok(Scope::ProcessGroup));
        assert_eq!(signal_scope(PIDFD_SIGNAL_THREAD | PIDFD_SIGNAL_THREAD_GROUP, thread), Err(EINVAL));
        assert_eq!(signal_scope(8, thread), Err(EINVAL));
    }
}

/// DEV-630(2)(e): with PROCESS_MANAGER busy, a pidfd reports what the
/// process published as it ended, so a zero-timeout poll sees an exited
/// child.
#[test]
fn k47_pidfd_readiness_does_not_need_the_process_manager() {
    use pidfd_rules::{published_life, readiness, Life};
    // A process pidfd: exited once the group has; a thread pidfd: once its row has.
    assert_eq!(published_life(false, false, true, false), Life::Running);
    assert_eq!(published_life(false, true, true, false), Life::Exited);
    assert_eq!(published_life(true, false, true, false), Life::Exited);
    assert_eq!(published_life(true, false, false, false), Life::Running);
    assert_eq!(published_life(false, true, true, true), Life::Reaped);
    // The lock busy (no exact answer): the published life, not "not ready".
    assert_eq!(readiness(None, Life::Exited), 0x1);
    assert_eq!(readiness(None, Life::Reaped), 0x11);
    assert_eq!(readiness(None, Life::Running), 0);
    assert_eq!(readiness(Some(Life::Exited), Life::Running), 0x1);
}

/// poll(2) on a pidfd and waitid(2) P_PIDFD on a PIDFD_NONBLOCK one.
#[test]
fn k47_pidfd_readiness_and_nonblocking_waitid() {
    use pidfd_rules::{poll_bits, waitid_nothing, waitid_options, Life, P_PIDFD};
    assert_eq!(P_PIDFD, 3);
    assert_eq!(poll_bits(Life::Running), 0);
    assert_eq!(poll_bits(Life::Exited), 0x1);
    assert_eq!(poll_bits(Life::Reaped), 0x11);
    // WEXITED (4) alone on a nonblocking pidfd: waits as WNOHANG, EAGAIN when empty.
    let (options, eagain) = waitid_options(4, true);
    assert_eq!((options, eagain), (5, true));
    assert_eq!(waitid_nothing(eagain), Err(EAGAIN));
    // The caller's own WNOHANG returns 0 when empty, as on a blocking pidfd.
    assert_eq!(waitid_options(5, true), (5, false));
    assert_eq!(waitid_options(4, false), (4, false));
    assert_eq!(waitid_nothing(false), Ok(()));
}

/// pidfd_send_signal(2): si_signo must be the signal, and a siginfo
/// claiming to come from kill or tkill goes only to the caller. The flags
/// are the scope (`k47_pidfd_send_signal_takes_its_scope_flags`).
#[test]
fn k47_pidfd_send_signal_checks_its_siginfo() {
    use pidfd_rules::send_info;
    const SI_QUEUE: i32 = -1;
    assert_eq!(send_info(10, 12, SI_QUEUE, false), Err(EINVAL));
    assert_eq!(send_info(10, 10, SI_QUEUE, false), Ok(()));
    assert_eq!(send_info(10, 10, 0, false), Err(EPERM));
    assert_eq!(send_info(10, 10, -6, false), Err(EPERM));
    assert_eq!(send_info(10, 10, 0, true), Ok(()));
}
