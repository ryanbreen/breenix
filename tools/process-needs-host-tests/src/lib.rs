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
#[path = "../../../kernel/src/fs/procfs/oom_score_adj.rs"]
mod oom_score_adj;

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

use syscall::errno::{EAGAIN, EINVAL, ENOENT, EPERM, ESRCH};

/// pidfd_open(2): a positive PID, flags 0 or PIDFD_NONBLOCK, and the leader
/// of a process that has not been reaped.
#[test]
fn k47_pidfd_open_takes_a_living_or_zombie_group_leader() {
    use pidfd_rules::{open_args, open_target, Row, PIDFD_NONBLOCK};
    assert_eq!(open_args(0, 0), Err(EINVAL));
    assert_eq!(open_args(-1, 0), Err(EINVAL));
    assert_eq!(open_args(5, 1), Err(EINVAL));
    // O_CLOEXEC is no pidfd_open flag; the descriptor is close-on-exec anyway.
    assert_eq!(open_args(5, 0o2000000), Err(EINVAL));
    assert_eq!(open_args(5, 0), Ok(()));
    assert_eq!(open_args(5, PIDFD_NONBLOCK), Ok(()));
    assert_eq!(PIDFD_NONBLOCK, 0o4000);
    assert_eq!(open_target(5, Row::Gone), Err(ESRCH));
    assert_eq!(open_target(5, Row::Present { group: 5 }), Ok(()));
    assert_eq!(open_target(6, Row::Present { group: 5 }), Err(ENOENT));
}

/// poll(2) on a pidfd and waitid(2) P_PIDFD on a PIDFD_NONBLOCK one.
#[test]
fn k47_pidfd_readiness_and_nonblocking_waitid() {
    use pidfd_rules::{poll_bits, waitid_nothing, waitid_options, Life, P_PIDFD};
    assert_eq!(P_PIDFD, 3);
    assert_eq!(poll_bits(Life::Running), 0);
    assert_eq!(poll_bits(Life::Exited), 0x1);
    assert_eq!(poll_bits(Life::Reaped), 0x11);
    // WEXITED (4) alone on a nonblocking pidfd: waits as WNOHANG, EAGAIN if nothing.
    let (options, eagain) = waitid_options(4, true);
    assert_eq!((options, eagain), (5, true));
    assert_eq!(waitid_nothing(eagain), Err(EAGAIN));
    // The caller's own WNOHANG returns 0 for nothing, as on a blocking pidfd.
    assert_eq!(waitid_options(5, true), (5, false));
    assert_eq!(waitid_options(4, false), (4, false));
    assert_eq!(waitid_nothing(false), Ok(()));
}

/// pidfd_send_signal(2): flags must be 0, si_signo must be the signal, and
/// a siginfo claiming to come from kill or tkill goes only to the caller.
#[test]
fn k47_pidfd_send_signal_checks_its_siginfo() {
    use pidfd_rules::send_info;
    const SI_QUEUE: i32 = -1;
    assert_eq!(send_info(10, 1, 10, SI_QUEUE, false), Err(EINVAL));
    assert_eq!(send_info(10, 0, 12, SI_QUEUE, false), Err(EINVAL));
    assert_eq!(send_info(10, 0, 10, SI_QUEUE, false), Ok(()));
    assert_eq!(send_info(10, 0, 10, 0, false), Err(EPERM));
    assert_eq!(send_info(10, 0, 10, -6, false), Err(EPERM));
    assert_eq!(send_info(10, 0, 10, 0, true), Ok(()));
}
