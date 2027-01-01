//! Allocation-free formatting of `/proc/<pid>/stat` in Linux's field layout
//! (proc_pid_stat(5)): 52 space-separated fields on one line.

use alloc::vec::Vec;
use core::fmt::Write;

/// Clock ticks per second of the time fields, Linux's USER_HZ.
pub(super) const USER_HZ: u64 = 100;

/// What a process's stat line reports. Fields Breenix does not track are
/// written as 0, as Linux writes the fields it hides.
pub(super) struct PidStat<'a> {
    pub pid: u64,
    /// The command name, which can hold any byte but NUL.
    pub comm: &'a [u8],
    pub state: u8,
    pub ppid: u64,
    pub pgrp: u64,
    pub session: u64,
    pub tty_nr: u64,
    /// Foreground process group of the controlling terminal, or -1.
    pub tpgid: i64,
    pub faults: [u64; 4],
    pub processor: u64,
    pub utime_ns: u64,
    pub stime_ns: u64,
    pub cutime_ns: u64,
    pub cstime_ns: u64,
    pub nice: i8,
    pub num_threads: u64,
    /// Milliseconds after boot at which the process started.
    pub start_ms: u64,
    pub vsize: u64,
    pub rss_pages: u64,
    /// Pending, blocked, ignored and caught signals: bit `n - 1` is signal `n`.
    pub pending: u64,
    pub blocked: u64,
    pub ignored: u64,
    pub caught: u64,
    /// Real-time priority, 1 to 99 under SCHED_FIFO and SCHED_RR, else 0.
    pub rt_priority: u32,
    /// The time that it waited for a disk.
    pub blkio_ns: u64,
    /// Scheduling policy, as sched_setscheduler numbers it.
    pub policy: u32,
    /// The signal that the parent gets when it ends, -1 for a thread.
    pub exit_signal: i32,
    pub exit_code: i32,
    /// Where the arguments and the environment start and end, which a program
    /// that sets its title reads here. 0 for a reader who may not look into
    /// the process.
    pub strings: [u64; 4],
}

const SCHED_FIFO: u32 = 1;
const SCHED_RR: u32 = 2;

/// Field 18, as Linux computes it: -1 - rt_priority under a real-time policy
/// (-2 to -100), else 20 + nice (0 to 39).
fn priority(s: &PidStat) -> i64 {
    if s.policy == SCHED_FIFO || s.policy == SCHED_RR {
        -1 - s.rt_priority as i64
    } else {
        20 + s.nice as i64
    }
}

/// Linux's encoding of a device number in `tty_nr`: minor bits 0-7 and
/// 20-31, major bits 8-19.
pub(super) fn tty_nr(major: u32, minor: u32) -> u64 {
    let (major, minor) = (major as u64, minor as u64);
    (minor & 0xff) | ((major & 0xfff) << 8) | ((minor & !0xff) << 12)
}

/// The status wait reports for a process that ended with `code`: a negative
/// code is the signal that ended it.
pub(super) fn exit_status(code: i32) -> i32 {
    if code < 0 {
        -code & 0xff
    } else {
        (code & 0xff) << 8
    }
}

fn ticks(ns: u64) -> u64 {
    ns / (1_000_000_000 / USER_HZ)
}

/// The most bytes `write` produces: 52 fields of at most 20 digits and a
/// sign, their separators, and the command name and its parentheses.
pub(super) const MAX_LEN: usize = 52 * 22 + 2 + 64;

/// Text at the end of bytes, in the room that the caller reserved.
struct Tail<'a>(&'a mut Vec<u8>);

impl core::fmt::Write for Tail<'_> {
    fn write_str(&mut self, part: &str) -> core::fmt::Result {
        self.0.extend_from_slice(part.as_bytes());
        Ok(())
    }
}

/// Write the stat line, newline included, into the `MAX_LEN` bytes of room
/// that `line` has.
pub(super) fn write(line: &mut Vec<u8>, s: &PidStat) -> core::fmt::Result {
    write!(Tail(line), "{} (", s.pid)?;
    line.extend_from_slice(s.comm);
    let mut out = Tail(line);
    // pid (comm) state ppid pgrp session tty_nr tpgid flags minflt cminflt
    // majflt cmajflt utime stime cutime cstime priority nice num_threads
    // itrealvalue starttime vsize rss rsslim
    write!(
        out,
        ") {} {} {} {} {} {} 0 {} {} {} {} {} {} {} {} {} {} {} 0 {} {} {} {}",
        s.state as char,
        s.ppid,
        s.pgrp,
        s.session,
        s.tty_nr,
        s.tpgid,
        s.faults[0],
        s.faults[1],
        s.faults[2],
        s.faults[3],
        ticks(s.utime_ns),
        ticks(s.stime_ns),
        ticks(s.cutime_ns),
        ticks(s.cstime_ns),
        priority(s),
        s.nice,
        s.num_threads,
        s.start_ms / (1_000 / USER_HZ),
        s.vsize,
        s.rss_pages,
        u64::MAX,
    )?;
    // startcode endcode startstack kstkesp kstkeip signal blocked sigignore
    // sigcatch wchan nswap cnswap, then exit_signal, processor,
    // rt_priority, policy, delayacct_blkio_ticks, guest_time, cguest_time,
    // start_data end_data start_brk arg_start arg_end env_start env_end
    // exit_code
    writeln!(
        out,
        " 0 0 0 0 0 {} {} {} {} 0 0 0 {} {} {} {} {} 0 0 0 0 0 {} {} {} {} {}",
        s.pending, s.blocked, s.ignored, s.caught, s.exit_signal, s.processor, s.rt_priority, s.policy,
        ticks(s.blkio_ns),
        s.strings[0], s.strings[1], s.strings[2], s.strings[3], s.exit_code
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> PidStat<'static> {
        PidStat {
            pid: 42,
            comm: b"sh",
            state: b'S',
            ppid: 7,
            pgrp: 42,
            session: 7,
            tty_nr: tty_nr(5, 1),
            tpgid: -1,
            faults: [0; 4],
            processor: 0,
            utime_ns: 250_000_000,
            stime_ns: 19_999_999,
            cutime_ns: 0,
            cstime_ns: 1_000_000_000,
            nice: 5,
            num_threads: 1,
            start_ms: 12_345,
            vsize: 8192,
            rss_pages: 2,
            pending: 0,
            blocked: 0,
            ignored: 0,
            caught: 0,
            rt_priority: 0,
            blkio_ns: 0,
            policy: 0,
            exit_signal: 17,
            exit_code: 0,
            strings: [0; 4],
        }
    }

    fn line(s: &PidStat) -> String {
        let mut out = Vec::new();
        write(&mut out, s).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn fault_and_cpu_columns() {
        let mut s = sample();
        s.faults = [2, 3, 5, 7];
        s.processor = 9;
        s.blkio_ns = 120_000_000;
        let text = line(&s);
        let fields: Vec<_> = text.split_whitespace().collect();
        assert_eq!(&fields[9..13], &["2", "3", "5", "7"]);
        assert_eq!([fields[38], fields[41]], ["9", "12"]);
    }

    #[test]
    fn fifty_two_fields_in_linux_order() {
        let text = line(&sample());
        assert!(text.ends_with('\n'));
        let fields: Vec<&str> = text.trim_end().split(' ').collect();
        assert_eq!(fields.len(), 52);
        assert_eq!(&fields[..8], &["42", "(sh)", "S", "7", "42", "7", "1281", "-1"]);
        // utime, stime, cutime, cstime in USER_HZ ticks
        assert_eq!(&fields[13..17], &["25", "1", "0", "100"]);
        // priority 20 + nice, nice, num_threads
        assert_eq!(&fields[17..20], &["25", "5", "1"]);
        assert_eq!(fields[21], "1234");
        assert_eq!(fields[22], "8192");
        assert_eq!(fields[23], "2");
        assert_eq!(fields[37], "17");
    }

    #[test]
    fn largest_values_fit_max_len() {
        let mut s = sample();
        s.comm = b"a_rather_long_p";
        s.pid = u64::MAX;
        (s.ppid, s.pgrp, s.session, s.tty_nr) = (u64::MAX, u64::MAX, u64::MAX, u64::MAX);
        s.tpgid = i64::MIN;
        (s.utime_ns, s.stime_ns, s.cutime_ns, s.cstime_ns) = (u64::MAX, u64::MAX, u64::MAX, u64::MAX);
        (s.num_threads, s.start_ms, s.vsize, s.rss_pages) = (u64::MAX, u64::MAX, u64::MAX, u64::MAX);
        (s.pending, s.blocked, s.ignored, s.caught) = (u64::MAX, u64::MAX, u64::MAX, u64::MAX);
        (s.rt_priority, s.policy) = (99, 2);
        (s.exit_code, s.strings) = (i32::MIN, [u64::MAX; 4]);
        assert!(line(&s).len() <= MAX_LEN);
    }

    #[test]
    fn comm_with_spaces_and_parentheses_stays_one_field_to_the_last_paren() {
        let mut s = sample();
        s.comm = b"a) b (c";
        let text = line(&s);
        let (head, rest) = text.rsplit_once(')').unwrap();
        assert_eq!(head, "42 (a) b (c");
        assert_eq!(rest.trim_end().split(' ').count(), 51);
    }

    #[test]
    fn negative_nice_and_exit_code() {
        let s = PidStat { nice: -20, state: b'Z', exit_code: 3 << 8, ..sample() };
        let text = line(&s);
        let fields: Vec<&str> = text.trim_end().split(' ').collect();
        assert_eq!(fields[2], "Z");
        assert_eq!(&fields[17..19], &["0", "-20"]);
        assert_eq!(fields[51], "768");
    }

    #[test]
    fn real_time_policy_priority_and_signal_sets() {
        let mut s = sample();
        (s.policy, s.rt_priority) = (SCHED_FIFO, 10);
        (s.pending, s.blocked, s.ignored, s.caught) = (1 << 14, 1 << 9, 1 << 12, 1 << 1);
        let text = line(&s);
        let fields: Vec<&str> = text.trim_end().split(' ').collect();
        assert_eq!(fields[17], "-11");
        assert_eq!(&fields[30..34], &["16384", "512", "4096", "2"]);
        assert_eq!(&fields[39..41], &["10", "1"]);
    }

    #[test]
    fn strings_are_fields_48_to_51() {
        let s = PidStat { strings: [0x100, 0x10a, 0x10a, 0x200], ..sample() };
        let text = line(&s);
        let fields: Vec<&str> = text.trim_end().split(' ').collect();
        assert_eq!(&fields[47..], &["256", "266", "266", "512", "0"]);
    }

    #[test]
    fn exit_status_matches_wait() {
        assert_eq!(exit_status(3), 0x300);
        assert_eq!(exit_status(-9), 9);
        assert_eq!(exit_status(0), 0);
    }

    #[test]
    fn pty_device_numbers_use_linux_encoding() {
        assert_eq!(tty_nr(136, 0), 0x8800);
        assert_eq!(tty_nr(136, 300), (300 & 0xff) | (136 << 8) | ((300 & !0xff) << 12));
    }
}
