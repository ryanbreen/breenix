//! The version 3 process accounting record of acct(5), 64 bytes in native
//! byte order, apart from kernel state so host tests can check it. Field
//! offsets: ac_flag 0, ac_version 1, ac_tty 2, ac_exitcode 4, ac_uid 8,
//! ac_gid 12, ac_pid 16, ac_ppid 20, ac_btime 24, ac_etime 28, ac_utime 32,
//! ac_stime 34, ac_mem 36, ac_io 38, ac_rw 40, ac_minflt 42, ac_majflt 44,
//! ac_swaps 46, ac_comm 48 (ACCT_COMM, 16 bytes).

/// The length of one record.
pub const RECORD_LEN: usize = 64;
/// acct(5) ac_version for this layout.
pub const ACCT_VERSION: u8 = 3;
/// acct(5) ac_flag bits: forked but did not exec, used superuser
/// privileges, dumped core, killed by a signal.
pub const AFORK: u8 = 0x01;
pub const ASU: u8 = 0x02;
pub const ACORE: u8 = 0x08;
pub const AXSIG: u8 = 0x10;
/// The clock ticks the times count, sysconf(_SC_CLK_TCK).
pub const AHZ: u64 = 100;

/// acct(5) comp_t: a 13-bit mantissa and a 3-bit base-8 exponent, the value
/// being mantissa << (3 * exponent). Rounds to nearest; a value past the
/// largest encoding gives the largest.
pub fn comp_t(value: u64) -> u16 {
    let mut mantissa = value;
    let mut exponent = 0u16;
    while mantissa > 0x1fff {
        mantissa = (mantissa >> 3) + ((mantissa >> 2) & 1);
        exponent += 1;
    }
    if exponent > 7 {
        return 0xffff;
    }
    (exponent << 13) | mantissa as u16
}

/// ac_flag for a process that forked without exec (`forked`), used its
/// privilege (`privileged`), and ended with wait status `status`.
pub fn flags(forked: bool, privileged: bool, status: u32) -> u8 {
    let mut flags = 0;
    if forked {
        flags |= AFORK;
    }
    if privileged {
        flags |= ASU;
    }
    if status & 0x7f != 0 {
        flags |= AXSIG;
    }
    if status & 0x80 != 0 {
        flags |= ACORE;
    }
    flags
}

/// acct(5) ac_mem, the average memory use in kilobytes: `area` resident
/// page-milliseconds over `elapsed` milliseconds, 4 KiB a page. A process
/// that ends within the clock tick it began has no elapsed time to average
/// over, and reports `peak_kb`, the one size it was seen at.
pub fn average_kb(area: u64, elapsed: u64, peak_kb: u64) -> u64 {
    if elapsed == 0 {
        return peak_kb;
    }
    area.saturating_mul(4) / elapsed
}

/// acct(5) ac_tty: a 16-bit device number, major in the high byte.
pub fn tty(major: u32, minor: u32) -> u16 {
    (((major & 0xff) << 8) | (minor & 0xff)) as u16
}

/// What one record says about one process.
#[derive(Clone, Copy, Debug, Default)]
pub struct Exit {
    pub flags: u8,
    pub tty: u16,
    /// The wait status, as wait(2) reports it.
    pub status: u32,
    /// Real user and group IDs.
    pub uid: u32,
    pub gid: u32,
    pub pid: u32,
    pub ppid: u32,
    /// Seconds since the Epoch at which the process began.
    pub btime: u32,
    /// Elapsed, user, and system time in clock ticks.
    pub etime: u64,
    pub utime: u64,
    pub stime: u64,
    /// Memory in kilobytes.
    pub mem_kb: u64,
    pub minflt: u64,
    pub majflt: u64,
    /// The command name, NUL-terminated within ACCT_COMM bytes.
    pub comm: [u8; 16],
}

/// The command name field: at most 15 bytes of `name` and a NUL.
pub fn comm(name: &[u8]) -> [u8; 16] {
    let mut out = [0; 16];
    let len = name.len().min(15);
    out[..len].copy_from_slice(&name[..len]);
    out
}

/// The 64 bytes of `exit`'s record.
pub fn encode(exit: &Exit) -> [u8; RECORD_LEN] {
    let mut out = [0u8; RECORD_LEN];
    out[0] = exit.flags;
    out[1] = ACCT_VERSION;
    out[2..4].copy_from_slice(&exit.tty.to_ne_bytes());
    out[4..8].copy_from_slice(&exit.status.to_ne_bytes());
    out[8..12].copy_from_slice(&exit.uid.to_ne_bytes());
    out[12..16].copy_from_slice(&exit.gid.to_ne_bytes());
    out[16..20].copy_from_slice(&exit.pid.to_ne_bytes());
    out[20..24].copy_from_slice(&exit.ppid.to_ne_bytes());
    out[24..28].copy_from_slice(&exit.btime.to_ne_bytes());
    out[28..32].copy_from_slice(&(exit.etime as f32).to_ne_bytes());
    let counts = [exit.utime, exit.stime, exit.mem_kb, 0, 0, exit.minflt, exit.majflt, 0];
    for (i, value) in counts.into_iter().enumerate() {
        out[32 + 2 * i..34 + 2 * i].copy_from_slice(&comp_t(value).to_ne_bytes());
    }
    out[48..64].copy_from_slice(&exit.comm);
    out
}
