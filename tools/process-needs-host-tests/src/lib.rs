//! Host tests for the process interfaces of ruling DEV-618 lane (a): the
//! pidfd rules (K47), the acct(5) record (K55), and oom_score_adj (K44);
//! and of kernel wave 2 lane 1 (DEV-640(3)(h)): the execution domain (K49)
//! and sched_attr with the nice quantum (K53); and of wave 2b (DEV-664(2)):
//! the namespace links, their ioctls, and setns (K48 phase a), and the
//! capability sets and requests (K50). The seccomp filters (K51, ruling
//! DEV-666) keep their tests in their own module.
#![cfg(test)]
#![feature(allocator_api)]

extern crate alloc;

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
#[path = "../../../kernel/src/process/persona.rs"]
mod persona;
#[path = "../../../kernel/src/syscall/sched_attr.rs"]
mod sched_attr;
#[path = "../../../kernel/src/task/nice_quantum.rs"]
mod nice_quantum;
#[path = "../../../kernel/src/process/seccomp.rs"]
mod seccomp;
#[path = "../../../kernel/src/process/namespace.rs"]
pub mod namespace;
#[path = "../../../kernel/src/syscall/namespace_rules.rs"]
mod namespace_rules;

#[path = "../../../kernel/src/process/capability.rs"]
mod capability;
#[allow(dead_code)] // The tests make only capget and capset calls.
#[path = "../../../kernel/src/syscall/capability.rs"]
mod capability_calls;
mod capability_rows;

/// What `capability_calls` uses of the kernel, over `capability_rows`' table.
mod process {
    pub(crate) use crate::capability;
    pub use crate::namespace;
    pub use crate::capability_rows::{manager, Process, ProcessId, ProcessManager};
}
mod task {
    pub mod scheduler {
        pub use crate::capability_rows::current_thread_id;
    }
}
pub enum SyscallResult {
    Ok(u64),
    Err(u64),
}
/// User copies: the tests pass addresses of their own.
mod userptr {
    pub fn copy_from_user<T: Copy>(ptr: *const T) -> Result<T, u64> {
        // SAFETY: a test passes the address of a live value of this type.
        Ok(unsafe { ptr.read_unaligned() })
    }
    pub fn copy_to_user<T: Copy>(ptr: *mut T, value: &T) -> Result<(), u64> {
        // SAFETY: as for copy_from_user.
        unsafe { ptr.write_unaligned(*value) };
        Ok(())
    }
    pub fn read_user_bytes(dst: *mut u8, src: u64, len: usize) -> Result<(), u64> {
        // SAFETY: a test passes a buffer of capget(2)'s two data elements.
        unsafe { std::ptr::copy(src as *const u8, dst, len) };
        Ok(())
    }
    pub fn write_user_bytes(dst: u64, src: *const u8, len: usize) -> Result<(), u64> {
        read_user_bytes(dst as *mut u8, src as u64, len)
    }
}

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

/// personality(2): 0xffffffff queries; PER_LINUX, and PER_LINUX32 where a
/// 32-bit domain exists, take the flags whose effect holds (UNAME26,
/// ADDR_NO_RANDOMIZE, and the two "No effect" flags); any other domain
/// or flag is refused with EINVAL ("unable to change the personality").
#[test]
fn k49_personality_takes_the_domains_and_flags_it_can_honour() {
    use persona::{request, Request, ADDR_NO_RANDOMIZE, PER_LINUX, PER_LINUX32, SHORT_INODE, UNAME26, WHOLE_SECONDS};
    assert_eq!(request(0xffff_ffff, true), Ok(Request::Query));
    // A sign-extended -1 is the same query: the domain is a 32-bit value.
    assert_eq!(request(u64::MAX, false), Ok(Request::Query));
    assert_eq!(request(u64::from(PER_LINUX), false), Ok(Request::Set(0)));
    let flags = UNAME26 | ADDR_NO_RANDOMIZE | SHORT_INODE | WHOLE_SECONDS;
    assert_eq!(request(u64::from(flags), false), Ok(Request::Set(flags)));
    assert_eq!(request(u64::from(PER_LINUX32 | UNAME26), true), Ok(Request::Set(PER_LINUX32 | UNAME26)));
    // personality(2): on 64-bit ARM, PER_LINUX32 is refused where 32-bit
    // programs cannot run, as they cannot on Breenix.
    assert_eq!(request(u64::from(PER_LINUX32), false), Err(EINVAL));
    // READ_IMPLIES_EXEC (W^X stays), MMAP_PAGE_ZERO, ADDR_COMPAT_LAYOUT,
    // ADDR_LIMIT_32BIT, ADDR_LIMIT_3GB, STICKY_TIMEOUTS, FDPIC_FUNCPTRS.
    for flag in [0x040_0000u64, 0x010_0000, 0x020_0000, 0x080_0000, 0x800_0000, 0x400_0000, 0x008_0000] {
        assert_eq!(request(flag, true), Err(EINVAL), "{flag:#x}");
    }
    // Another execution domain: PER_BSD (6), PER_SVR4 (0x68 with its flags'
    // low byte), PER_LINUX32_3GB's domain with ADDR_LIMIT_3GB.
    for domain in [6u64, 0x0068, 0x0800_0008] {
        assert_eq!(request(domain, true), Err(EINVAL), "{domain:#x}");
    }
}

/// uname(2) under the execution domain: PER_LINUX32 names the 32-bit
/// machine, and UNAME26 reports 2.6.(40+x) for release MAJOR.x.
#[test]
fn k49_uname_follows_the_execution_domain() {
    use persona::{machine, release, PER_LINUX32, UNAME26};
    assert_eq!(machine(0, b"x86_64"), b"x86_64");
    assert_eq!(machine(PER_LINUX32, b"x86_64"), b"i686");
    assert_eq!(machine(PER_LINUX32 | UNAME26, b"x86_64"), b"i686");
    let mut buf = [0u8; 64];
    assert_eq!(release(0, "0.1.0", &mut buf), b"0.1.0");
    assert_eq!(release(UNAME26, "0.1.0", &mut buf), b"2.6.41.0");
    assert_eq!(release(UNAME26, "3.7", &mut buf), b"2.6.47");
    assert_eq!(release(UNAME26, "6.18-rc1", &mut buf), b"2.6.58-rc1");
    // A release without a minor number is reported as it is.
    assert_eq!(release(UNAME26, "breenix", &mut buf), b"breenix");
}

/// struct sched_attr as sched_setattr(2) lays it out: VER0 is the first 48
/// bytes, and the utilization fields bring it to 56.
#[test]
fn k53_sched_attr_layout() {
    use sched_attr::{SchedAttr, SIZE, VER0};
    assert_eq!((VER0, SIZE), (48, 56));
    let attr = SchedAttr {
        size: 56, policy: 2, flags: 1, nice: -3, priority: 7, runtime: 8, deadline: 9, period: 10, util_min: 11,
        util_max: 1024,
    };
    let bytes = attr.to_bytes();
    assert_eq!(&bytes[0..4], &56u32.to_ne_bytes());
    assert_eq!(&bytes[4..8], &2u32.to_ne_bytes());
    assert_eq!(&bytes[8..16], &1u64.to_ne_bytes());
    assert_eq!(&bytes[16..20], &(-3i32).to_ne_bytes());
    assert_eq!(&bytes[20..24], &7u32.to_ne_bytes());
    assert_eq!(&bytes[40..48], &10u64.to_ne_bytes());
    assert_eq!(&bytes[48..52], &11u32.to_ne_bytes());
    assert_eq!(&bytes[52..56], &1024u32.to_ne_bytes());
    assert_eq!(SchedAttr::from_bytes(&bytes), attr);
}

/// The sizes the two calls take: below VER0 is EINVAL; sched_getattr takes
/// up to a page and copies at most its own 56 bytes; sched_setattr reads
/// what it is given, and a size beyond a page is E2BIG.
#[test]
fn k53_sched_attr_sizes() {
    use sched_attr::{get_size, set_size};
    const E2BIG: i32 = 7;
    assert_eq!(get_size(47), Err(EINVAL));
    assert_eq!(get_size(48), Ok(48));
    assert_eq!(get_size(56), Ok(56));
    assert_eq!(get_size(4096), Ok(56));
    assert_eq!(get_size(4097), Err(EINVAL));
    assert_eq!(set_size(0), Err(EINVAL));
    assert_eq!(set_size(47), Err(EINVAL));
    assert_eq!(set_size(48), Ok(48));
    assert_eq!(set_size(64), Ok(64));
    assert_eq!(set_size(4097), Err(E2BIG));
}

/// sched_setattr(2)'s checks: an unknown flag, a deadline flag, or a policy
/// or priority sched_setscheduler would refuse is EINVAL; a utilization
/// clamp is EOPNOTSUPP (DEV-640(3)(c)); the nice value applies to
/// SCHED_OTHER and SCHED_BATCH, clamped to -20..19 as setpriority(2) does.
#[test]
fn k53_sched_setattr_checks() {
    use sched_attr::{request, Request, SchedAttr};
    const EOPNOTSUPP: i32 = 95;
    let attr = |policy: u32, flags: u64, nice: i32, priority: u32| SchedAttr {
        size: 48, policy, flags, nice, priority, ..SchedAttr::default()
    };
    assert_eq!(
        request(&attr(0, 0, 5, 0)),
        Ok(Request { policy: 0, priority: 0, reset_on_fork: false, nice: Some(5) })
    );
    assert_eq!(
        request(&attr(1, 1, 5, 50)),
        Ok(Request { policy: 1, priority: 50, reset_on_fork: true, nice: None })
    );
    assert_eq!(request(&attr(3, 0, 40, 0)).map(|r| r.nice), Ok(Some(19)));
    assert_eq!(request(&attr(0, 0, -40, 0)).map(|r| r.nice), Ok(Some(-20)));
    assert_eq!(request(&attr(5, 0, -5, 0)).map(|r| r.nice), Ok(None));
    // Clamps, alone or with SCHED_FLAG_KEEP_ALL as uclampset sends them.
    for flags in [0x20, 0x40, 0x60, 0x18 | 0x20] {
        assert_eq!(request(&attr(0, flags, 0, 0)), Err(EOPNOTSUPP), "{flags:#x}");
    }
    // RECLAIM, DL_OVERRUN, KEEP_POLICY, KEEP_PARAMS, and an unknown bit.
    for flags in [0x02, 0x04, 0x08, 0x10, 0x80, 0x80 | 0x20] {
        assert_eq!(request(&attr(0, flags, 0, 0)), Err(EINVAL), "{flags:#x}");
    }
    // SCHED_DEADLINE (6) and unknown policies; real-time priority 0 or 100;
    // a priority with a normal policy.
    for bad in [attr(6, 0, 0, 0), attr(4, 0, 0, 0), attr(7, 0, 0, 0), attr(1, 0, 0, 0), attr(2, 0, 0, 100), attr(0, 0, 0, 1)] {
        assert_eq!(request(&bad), Err(EINVAL), "{bad:?}");
    }
}

/// sched_getattr(2)'s report: the kernel's size, the policy and its flag,
/// the nice value, and an unclamped thread's whole utilization range.
#[test]
fn k53_sched_getattr_reports_the_thread() {
    use sched_attr::{report, SchedAttr};
    assert_eq!(
        report(2, 30, true, -4),
        SchedAttr { size: 56, policy: 2, flags: 1, nice: -4, priority: 30, util_max: 1024, ..SchedAttr::default() }
    );
    assert_eq!(report(0, 0, false, 0).flags, 0);
}

/// The nice quantum (`task::nice_quantum`) as the timer and a round-robin run
/// queue apply it: two CPU-bound threads that each run a whole quantum in turn
/// on one CPU. Nice 0 keeps the timer's 10-tick quantum; each step of nice is
/// sched(7)'s factor of 1.25 within rounding; nice 19 gets one tick in eleven,
/// where equal turns gave it half; and the bounds hold at both ends.
#[test]
fn k53_nice_divides_a_shared_cpu() {
    use nice_quantum::{ticks, BASE_TICKS, MAX_TICKS};
    assert_eq!(ticks(0), BASE_TICKS);
    assert_eq!(BASE_TICKS, 10);
    let all: Vec<u32> = (-20..=19).map(ticks).collect();
    assert!(all.windows(2).all(|w| w[0] >= w[1]), "{all:?}");
    assert_eq!((ticks(-20), ticks(-11), ticks(-10)), (MAX_TICKS, MAX_TICKS, 93));
    assert_eq!((ticks(1), ticks(5), ticks(9), ticks(19)), (8, 3, 1, 1));
    assert_eq!((ticks(-128), ticks(127)), (MAX_TICKS, 1));
    // Where rounding is small, neighbours differ by 1.25 within 5%.
    for nice in -10..=0 {
        let ratio = f64::from(ticks(nice)) / f64::from(ticks(nice + 1));
        assert!((ratio / 1.25 - 1.0).abs() < 0.05, "nice {nice}: {ratio}");
    }
    // Round robin: each runs its quantum, then the other does.
    let share = |a: i8, b: i8, total: u32| {
        let (mut ran, mut used, mut turn) = ([0u32; 2], 0, 0);
        while used < total {
            let q = ticks(if turn == 0 { a } else { b }).min(total - used);
            ran[turn] += q;
            used += q;
            turn ^= 1;
        }
        ran
    };
    assert_eq!(share(0, 0, 1100), [550, 550]);
    assert_eq!(share(0, 19, 1100), [1000, 100]);
    assert_eq!(share(-20, 0, 1100), [1000, 100]);
}

/// CPU-bound SCHED_OTHER threads at the nice values `nice` share one CPU
/// that reschedules at each tick, for a timer deadline or a wakeup as well
/// as at the end of a quantum: the R240's sched-nice boot. The run queue is
/// in arrival order. At each reschedule the running thread, having run one
/// more tick of its turn, keeps the CPU when `keeps` says so and otherwise
/// goes behind the others, its turn over. Returns the ticks each ran.
fn split_under_reschedules(
    nice: &[i8],
    total: u32,
    keeps: impl Fn(u64, u32, bool, nice_quantum::Rivals) -> bool,
) -> Vec<u32> {
    use nice_quantum::{rivals, ticks};
    const RANK: u8 = 1;
    let mut ran = vec![0u32; nice.len()];
    let mut queue: std::collections::VecDeque<usize> = (0..nice.len()).collect();
    let mut used = 0u64;
    for _ in 0..total {
        let turn = queue[0];
        ran[turn] += 1;
        used += 1;
        let queued = queue.iter().skip(1).map(|&other| Some((RANK, nice[other])));
        let seen = rivals((RANK, nice[turn]), queued);
        if !keeps(used, ticks(nice[turn]), false, seen) {
            used = 0;
            queue.rotate_left(1);
        }
    }
    ran
}

/// K53: a reschedule that is not the end of a quantum does not end a turn
/// (`nice_quantum::keeps_turn`). Under the rule before it, which ended each
/// turn at each reschedule, nice 0 and nice 19 split the CPU evenly
/// whatever their quanta; under it they split it 10:1, as the quanta give,
/// and nice 5 gets its 3 ticks to nice 0's 10. Each thread keeps that share
/// when a peer at its own nice value competes too: nice 0, 0 and 5 split the
/// CPU 10:10:3, not 1:1:3. Threads that all share one nice value still take
/// turns at each reschedule, a turn ends at a yield, and a thread with no
/// rival of its rank queued lets the CPU look for other work.
#[test]
fn k53_a_reschedule_does_not_end_a_turn() {
    use nice_quantum::{keeps_turn, rivals, Rivals};
    let old_rule = |_: u64, _: u32, _: bool, _: Rivals| false;
    let split = |nice: &[i8], total| split_under_reschedules(nice, total, keeps_turn);
    assert_eq!(split_under_reschedules(&[0, 19], 1100, old_rule), [550, 550]);
    assert_eq!(split(&[0, 19], 1100), [1000, 100]);
    assert_eq!(split(&[19, 0], 1100), [100, 1000]);
    assert_eq!(split(&[0, 5], 1300), [1000, 300]);
    assert_eq!(split(&[0, 0], 1100), [550, 550]);
    // Mixed queues: a peer at the same nice value does not cost a thread
    // its weighted share, in any arrival order.
    assert_eq!(split(&[0, 0, 5], 1150), [500, 500, 150]);
    assert_eq!(split(&[5, 0, 0], 1150), [150, 500, 500]);
    assert_eq!(split(&[0, 5, 0], 1150), [500, 150, 500]);
    assert_eq!(split(&[0, 0, 19], 1050), [500, 500, 50]);
    assert_eq!(split(&[0, 5, 5], 1600), [1000, 300, 300]);
    assert_eq!(split(&[0, 0, 0], 1500), [500, 500, 500]);

    assert!(keeps_turn(9, 10, false, Rivals::OtherNice));
    assert!(!keeps_turn(10, 10, false, Rivals::OtherNice));
    assert!(!keeps_turn(1, 10, true, Rivals::OtherNice));
    assert!(!keeps_turn(1, 10, false, Rivals::SameNice));
    assert!(!keeps_turn(1, 10, false, Rivals::None));

    // Rank 1 at nice 0: threads of another rank, or of no nice-set turns
    // (no value), are no rivals; one at another nice value makes the queue
    // mixed whatever else is queued.
    let of = |queued: &[Option<(u8, i8)>]| rivals((1, 0), queued.iter().copied());
    assert_eq!(of(&[]), Rivals::None);
    assert_eq!(of(&[None, Some((2, 0)), Some((0, 0))]), Rivals::None);
    assert_eq!(of(&[Some((1, 0)), Some((2, 5))]), Rivals::SameNice);
    assert_eq!(of(&[Some((1, 19)), Some((1, -3))]), Rivals::OtherNice);
    assert_eq!(of(&[Some((1, 19)), Some((1, 0)), Some((1, 5))]), Rivals::OtherNice);
    assert_eq!(of(&[Some((1, 0)), Some((1, 5))]), Rivals::OtherNice);
}

/// namespaces(7): the ten links, what each names, and its text. The two
/// `_for_children` links name the same namespace as `pid` and `time`.
#[test]
fn k48_namespace_links_name_the_initial_namespaces() {
    use namespace::{Kind, Link};
    let names = [
        "cgroup", "ipc", "mnt", "net", "pid", "pid_for_children", "time", "time_for_children", "user", "uts",
    ];
    assert_eq!(Link::NAMES, names);
    for (slot, name) in names.into_iter().enumerate() {
        let link = Link::parse(name).unwrap();
        assert_eq!(link.slot(), slot);
        assert_eq!(link.kind().name(), name.trim_end_matches("_for_children"));
    }
    for absent in ["", "UTS", "uts/", "pid_for_childre", "0"] {
        assert_eq!(Link::parse(absent), None, "{absent:?}");
    }
    // libc crate CLONE_NEW*; each inode and flag names one namespace.
    let flags = [0x0200_0000, 0x0800_0000, 0x0002_0000, 0x4000_0000, 0x2000_0000, 0x80, 0x1000_0000, 0x0400_0000];
    assert_eq!(Kind::ALL.map(Kind::flag), flags);
    let mut inodes = Kind::ALL.map(Kind::inode);
    inodes.sort_unstable();
    assert!(inodes.windows(2).all(|pair| pair[0] < pair[1]));
}

/// ioctl_ns(2), and the answers Linux gave for its initial namespaces.
#[test]
fn k48_namespace_ioctls() {
    use namespace::Kind;
    use namespace_rules::{ioctl, Answer};
    use syscall::errno::{EINVAL, ENOTTY, EPERM};
    for kind in Kind::ALL {
        assert_eq!(ioctl(kind, 0xb703), Ok(Answer::Type(kind.flag())));
        let hierarchical = matches!(kind, Kind::Pid | Kind::User);
        assert_eq!(ioctl(kind, 0xb702), Err(if hierarchical { EPERM } else { EINVAL }), "{kind:?}");
        if kind == Kind::User {
            assert_eq!(ioctl(kind, 0xb701), Err(EPERM));
            assert_eq!(ioctl(kind, 0xb704), Ok(Answer::OwnerUid));
        } else {
            assert_eq!(ioctl(kind, 0xb701), Ok(Answer::Open(Kind::User)));
            assert_eq!(ioctl(kind, 0xb704), Err(EINVAL));
        }
        for unknown in [0u32, 0xb700, 0xb705, 0x8008_b705, 0x5401] {
            assert_eq!(ioctl(kind, unknown), Err(ENOTTY), "{unknown:#x}");
        }
    }
}

/// setns(2)'s nstype for a namespace file and for a pidfd.
#[test]
fn k48_setns_reads_its_type_argument() {
    use namespace::Kind;
    use namespace_rules::{one, several};
    use syscall::errno::EINVAL;
    for kind in Kind::ALL {
        assert_eq!(one(kind, 0), Ok(kind.flag()));
        assert_eq!(one(kind, kind.flag()), Ok(kind.flag()));
        for other in Kind::ALL.into_iter().filter(|other| *other != kind) {
            assert_eq!(one(kind, other.flag()), Err(EINVAL));
            assert_eq!(one(kind, other.flag() | kind.flag()), Err(EINVAL));
        }
        assert_eq!(one(kind, kind.flag() | 1), Err(EINVAL));
        assert_eq!(several(kind.flag()), Ok(kind.flag()));
        assert_eq!(several(kind.flag() | 1), Err(EINVAL));
    }
    let all = Kind::ALL.into_iter().fold(0, |mask, kind| mask | kind.flag());
    assert_eq!(several(all), Ok(all));
    assert_eq!(several(0), Err(EINVAL));
    assert_eq!(several(0x0001_0000), Err(EINVAL)); // CLONE_THREAD
}

/// unshare(2): the flags it takes, those only a process with one thread may
/// give, what each implies, and the kinds of namespace that are not made.
#[test]
fn k48_unshare_reads_its_flags() {
    use namespace::Kind;
    use namespace_rules::{unshare, Unshared, KINDS};
    use syscall::errno::EINVAL;
    const FS: u64 = 0x200;
    const FILES: u64 = 0x400;
    const SYSVSEM: u64 = 0x4_0000;
    let none = Unshared::default();
    assert_eq!(unshare(0, true), Ok(none));
    assert_eq!(unshare(FILES, true), Ok(Unshared { files: true, ..none }));
    assert_eq!(unshare(FS | SYSVSEM, true), Ok(Unshared { fs: true, undo: true, ..none }));
    // CLONE_VM, CLONE_SIGHAND, and CLONE_THREAD.
    for single in [0x100, 0x800, 0x1_0000] {
        assert_eq!(unshare(single, false), Ok(none), "{single:#x}");
        assert_eq!(unshare(single, true), Err(EINVAL), "{single:#x}");
    }
    let (mnt, uts, ipc) = (Kind::Mnt.flag(), Kind::Uts.flag(), Kind::Ipc.flag());
    assert_eq!(unshare(mnt.into(), false), Ok(Unshared { fs: true, kinds: mnt, ..none }));
    assert_eq!(unshare(uts.into(), true), Ok(Unshared { kinds: uts, ..none }));
    assert_eq!(unshare(ipc.into(), false), Ok(Unshared { undo: true, kinds: ipc, ..none }));
    assert_eq!(KINDS, mnt | uts | ipc);
    for kind in [Kind::Cgroup, Kind::Net, Kind::Pid, Kind::Time, Kind::User] {
        assert_eq!(unshare(kind.flag().into(), false), Err(EINVAL), "{kind:?}");
        assert_eq!(unshare((kind.flag() | uts).into(), false), Err(EINVAL), "{kind:?}");
    }
    // CSIGNAL, CLONE_VFORK, and a bit past the flag word.
    for unknown in [17, 0x4000, 1 << 32] {
        assert_eq!(unshare(unknown, false), Err(EINVAL), "{unknown:#x}");
    }
}

/// clone(2): what a new namespace cannot be combined with. The other flags and
/// the exit signal are not this rule's to judge.
#[test]
fn k48_clone_reads_its_namespace_flags() {
    use namespace::Kind;
    use namespace_rules::clone;
    use syscall::errno::EINVAL;
    const FS: u64 = 0x200;
    const SYSVSEM: u64 = 0x4_0000;
    let [mnt, uts, ipc] = [Kind::Mnt, Kind::Uts, Kind::Ipc].map(|kind| u64::from(kind.flag()));
    assert_eq!(clone(17), Ok(0)); // fork(2)
    assert_eq!(clone(0x003d_0f00), Ok(0)); // a thread
    assert_eq!(clone(mnt | uts | ipc | 17), Ok((mnt | uts | ipc) as u32));
    assert_eq!(clone(mnt | FS | 17), Err(EINVAL));
    assert_eq!(clone(ipc | SYSVSEM | 17), Err(EINVAL));
    assert_eq!(clone(uts | FS | SYSVSEM | 17), Ok(uts as u32));
    for kind in [Kind::Cgroup, Kind::Net, Kind::Pid, Kind::User] {
        assert_eq!(clone(u64::from(kind.flag()) | uts | 17), Err(EINVAL), "{kind:?}");
    }
    // CLONE_NEWTIME's bit is part of the exit signal here.
    assert_eq!(clone(Kind::Time.flag().into()), Ok(0));
}

/// setns(2)'s refusals, in the order Linux gave them: the caller's own user
/// namespace before privilege, a threaded time join before it too, and a
/// shared root and working directory after it.
#[test]
fn k48_setns_refusals_and_their_order() {
    use namespace::Kind;
    use namespace_rules::{join, Caller};
    use syscall::errno::{EINVAL, EPERM, EUSERS};
    let root = Caller { privileged: true, threaded: false, shares_fs: false };
    let user = Caller { privileged: false, ..root };
    let crowded = |caller: Caller| Caller { threaded: true, shares_fs: true, ..caller };
    for kind in Kind::ALL {
        let mask = kind.flag();
        let own_user = kind == Kind::User;
        assert_eq!(join(mask, root), if own_user { Err(EINVAL) } else { Ok(()) }, "{kind:?}");
        assert_eq!(join(mask, user), Err(if own_user { EINVAL } else { EPERM }), "{kind:?}");
        let threaded_root = match kind {
            Kind::User | Kind::Mnt => Err(EINVAL),
            Kind::Time => Err(EUSERS),
            _ => Ok(()),
        };
        assert_eq!(join(mask, crowded(root)), threaded_root, "{kind:?}");
        let threaded_user = match kind {
            Kind::User => EINVAL,
            Kind::Time => EUSERS,
            _ => EPERM,
        };
        assert_eq!(join(mask, crowded(user)), Err(threaded_user), "{kind:?}");
    }
    let (mnt, time, uts) = (Kind::Mnt.flag(), Kind::Time.flag(), Kind::Uts.flag());
    assert_eq!(join(mnt | time | uts, root), Ok(()));
    assert_eq!(join(mnt | uts, Caller { shares_fs: true, ..root }), Err(EINVAL));
    assert_eq!(join(time | uts, Caller { threaded: true, ..root }), Err(EUSERS));
    assert_eq!(join(time | uts, Caller { threaded: true, ..user }), Err(EPERM));
    assert_eq!(join(Kind::User.flag() | uts, user), Err(EINVAL));
}

/// K50: the sets follow the user IDs as capabilities(7) gives their "Effect of
/// user ID changes on capabilities": effective is full at effective user ID
/// 0, and permitted while any of the three IDs is 0. The values are those a
/// Linux 7.0 kernel gave for the same IDs, with the 41 capabilities 0 to 40.
#[test]
fn k50_the_sets_follow_the_user_ids() {
    use capability::{Sets, ALL};
    assert_eq!(ALL, 0x1ff_ffff_ffff);
    let sets = |effective, permitted| Sets { effective, permitted, inheritable: 0 };
    for (ids, want) in [
        ([0, 0, 0], sets(ALL, ALL)),
        ([1000, 0, 0], sets(ALL, ALL)),
        ([1000, 0, 1000], sets(ALL, ALL)),
        ([1000, 1000, 0], sets(0, ALL)),
        ([0, 1000, 1000], sets(0, ALL)),
        ([1000, 1000, 1000], sets(0, 0)),
    ] {
        assert_eq!(Sets::of(ids), want, "{ids:?}");
    }
}

/// K50: capset(2) takes the sets the caller has, ignoring bits past the last
/// capability. Adding to the permitted set, an effective set outside the
/// permitted one, and an unprivileged inheritable set are EPERM (capset(2));
/// a smaller set, which the user IDs cannot express, is EINVAL.
#[test]
fn k50_capset_takes_only_the_current_sets() {
    use capability::{check_set, Sets, ALL};
    use syscall::errno::{EINVAL, EPERM};
    let sets = |effective, permitted, inheritable| Sets { effective, permitted, inheritable };
    let root = Sets::of([0, 0, 0]);
    let user = Sets::of([1000, 1000, 1000]);
    let toggled = Sets::of([1000, 1000, 0]);
    for (now, new, want) in [
        (root, root, Ok(())),
        (root, sets(u64::MAX, u64::MAX, 1 << 63), Ok(())),
        (root, sets(0, 0, 0), Err(EINVAL)),
        (root, sets(ALL & !1, ALL, 0), Err(EINVAL)),
        (root, sets(ALL & !(1 << 21), ALL & !(1 << 21), 0), Err(EINVAL)),
        (root, sets(ALL, ALL, 1), Err(EINVAL)),
        (root, sets(1, 0, 0), Err(EPERM)),
        (user, user, Ok(())),
        (user, sets(0, 1, 0), Err(EPERM)),
        (user, sets(1, 0, 0), Err(EPERM)),
        (user, sets(0, 0, 1), Err(EPERM)),
        (user, root, Err(EPERM)),
        (toggled, toggled, Ok(())),
        // The IDs alone turn the effective set on.
        (toggled, sets(ALL, ALL, 0), Err(EINVAL)),
        (toggled, sets(0, 0, 0), Err(EINVAL)),
    ] {
        assert_eq!(check_set(now, new), want, "{now:?} to {new:?}");
    }
}

/// K50: capget(2)'s three versions and their data elements.
#[test]
fn k50_versions_and_data_words() {
    use capability::{elements, from_data, Data, Header, Sets, VERSION_3};
    assert_eq!([0x1998_0330, 0x2007_1026, 0x2008_0522, 0, 5].map(elements), [Some(1), Some(2), Some(2), None, None]);
    assert_eq!(VERSION_3, 0x2008_0522);
    assert_eq!((std::mem::size_of::<Header>(), std::mem::size_of::<Data>()), (8, 12));
    let data = Sets::of([0, 0, 0]).to_data();
    assert_eq!(data[0], Data { effective: u32::MAX, permitted: u32::MAX, inheritable: 0 });
    assert_eq!(data[1], Data { effective: 0x1ff, permitted: 0x1ff, inheritable: 0 });
    assert_eq!(from_data(&data), Sets::of([0, 0, 0]));
}

/// K50: the prctl(2) requests about capabilities and no_new_privs, with the
/// arguments and refusals a Linux 7.0 kernel gave, but for the two stubs that
/// would shrink what root holds: dropping a capability from the bounding set
/// is EPERM, and setting securebits is EINVAL for root and EPERM for a user.
#[test]
fn k50_prctl_requests() {
    use capability::{request, Request::*};
    use syscall::errno::{EINVAL, EPERM};
    const BAD: Option<Result<capability::Request, i32>> = Some(Err(EINVAL));
    let answer = |v| Some(Ok(Answer(v)));
    // PR_SET_NO_NEW_PRIVS and PR_GET_NO_NEW_PRIVS.
    assert_eq!(request(38, [1, 0, 0, 0]), Some(Ok(SetNoNewPrivs)));
    for args in [[0, 0, 0, 0], [2, 0, 0, 0], [1, 1, 0, 0], [1, 0, 1, 0], [1, 0, 0, 1], [1 << 32 | 1, 0, 0, 0]] {
        assert_eq!(request(38, args), BAD, "{args:?}");
    }
    assert_eq!(request(39, [0; 4]), Some(Ok(GetNoNewPrivs)));
    for args in [[1, 0, 0, 0], [0, 1, 0, 0], [0, 0, 1, 0], [0, 0, 0, 1]] {
        assert_eq!(request(39, args), BAD, "{args:?}");
    }
    // PR_CAPBSET_READ and PR_CAPBSET_DROP.
    for cap in [0, 40] {
        assert_eq!(request(23, [cap, 1, 1, 1]), answer(1));
        // EINVAL would read as "past the last capability" to a caller that counts up.
        assert_eq!(request(24, [cap, 0, 0, 0]), Some(Err(EPERM)));
    }
    for cap in [41, 63, 64, u64::MAX] {
        assert_eq!(request(23, [cap, 0, 0, 0]), BAD);
    }
    // PR_GET_SECUREBITS and PR_SET_SECUREBITS.
    assert_eq!(request(27, [1; 4]), answer(0));
    assert_eq!(request(28, [0; 4]), Some(Ok(Privileged(Ok(0)))));
    assert_eq!(request(28, [1, 0, 0, 0]), Some(Ok(Privileged(Err(EINVAL)))));
    // PR_CAP_AMBIENT: IS_SET, RAISE, LOWER, CLEAR_ALL.
    assert_eq!(request(47, [1, 40, 0, 0]), answer(0));
    assert_eq!(request(47, [2, 0, 0, 0]), Some(Err(EPERM)));
    assert_eq!(request(47, [3, 0, 0, 0]), answer(0));
    assert_eq!(request(47, [4, 0, 0, 0]), answer(0));
    for args in [
        [1, 41, 0, 0], [1, u64::MAX, 0, 0], [1, 0, 1, 0], [1, 0, 0, 1], [2, 41, 0, 0], [3, 41, 0, 0],
        [4, 1, 0, 0], [4, 0, 1, 0], [0, 0, 0, 0], [5, 0, 0, 0],
    ] {
        assert_eq!(request(47, args), BAD, "{args:?}");
    }
    // Not capability requests.
    for option in [0, 7, 8, 36, 37, 62] {
        assert_eq!(request(option, [0; 4]), None, "{option}");
    }
}
