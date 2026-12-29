//! What signalfd(2) takes and gives: its mask, and struct signalfd_siginfo. No
//! lock and no user memory, so a host test drives it.
use super::errno::EINVAL;

/// signalfd(2) SFD_CLOEXEC and SFD_NONBLOCK, which are O_CLOEXEC and O_NONBLOCK.
pub const SFD_CLOEXEC: u32 = 0o2000000;
pub const SFD_NONBLOCK: u32 = 0o4000;

/// The bytes of a signal set, and of one struct signalfd_siginfo.
pub const SET: u64 = 8;
pub const RECORD: usize = 128;

const SIGILL: u32 = 4;
const SIGBUS: u32 = 7;
const SIGFPE: u32 = 8;
const SIGKILL: u32 = 9;
const SIGSEGV: u32 = 11;
const SIGCHLD: u32 = 17;
const SIGSTOP: u32 = 19;
const SIGPOLL: u32 = 29;
const SIGSYS: u32 = 31;

const SI_KERNEL: i32 = 0x80;
const SI_USER: i32 = 0;
const SI_TIMER: i32 = -2;
const SI_SIGIO: i32 = -5;
const SI_TKILL: i32 = -6;

/// The flags of a call, and the size of the set it names.
pub fn check(flags: u32, size: u64) -> Result<(), i32> {
    if size != SET || flags & !(SFD_CLOEXEC | SFD_NONBLOCK) != 0 {
        return Err(EINVAL);
    }
    Ok(())
}

/// "It is not possible to receive SIGKILL or SIGSTOP signals via a signalfd file
/// descriptor; these signals are silently ignored if specified in mask."
pub fn mask(asked: u64) -> u64 {
    asked & !(1 << (SIGKILL - 1) | 1 << (SIGSTOP - 1))
}

/// Which fields of a siginfo a signal fills in (sigaction(2), "The siginfo_t
/// argument to a SA_SIGINFO handler").
enum Kind {
    Sender,
    Value,
    Timer,
    Child,
    Fault,
    Poll,
    Call,
}

fn kind(signal: u32, code: i32) -> Kind {
    match code {
        SI_USER | SI_TKILL | SI_KERNEL => Kind::Sender,
        SI_TIMER => Kind::Timer,
        SI_SIGIO => Kind::Poll,
        ..0 => Kind::Value,
        _ => match signal {
            SIGCHLD => Kind::Child,
            SIGILL | SIGBUS | SIGFPE | SIGSEGV => Kind::Fault,
            SIGPOLL => Kind::Poll,
            SIGSYS => Kind::Call,
            _ => Kind::Sender,
        },
    }
}

/// struct signalfd_siginfo for `signal`, whose siginfo_t is `info`. The layout is
/// the same on x86-64 and ARM64.
pub fn record(signal: u32, info: &[u64; 16]) -> [u8; RECORD] {
    let mut record = [0; RECORD];
    let word = |at: usize| (info[at / 8] >> (at % 8 * 8)) as u32;
    let mut put = |at: usize, value: u32| record[at..at + 4].copy_from_slice(&value.to_ne_bytes());
    let code = word(8) as i32;
    put(0, signal);
    put(4, word(4));
    put(8, code as u32);
    // The offsets in siginfo_t and in signalfd_siginfo.
    let fields: &[(usize, usize)] = match kind(signal, code) {
        Kind::Sender => &[(16, 12), (20, 16)],
        Kind::Value => &[(16, 12), (20, 16), (24, 44), (24, 48), (28, 52)],
        Kind::Timer => &[(16, 24), (20, 32), (24, 44), (24, 48), (28, 52)],
        Kind::Child => &[(16, 12), (20, 16), (24, 40), (32, 56), (36, 60), (40, 64), (44, 68)],
        Kind::Fault => &[(16, 72), (20, 76), (24, 80)],
        Kind::Poll => &[(16, 28), (24, 20)],
        Kind::Call => &[(16, 88), (20, 92), (24, 84), (28, 96)],
    };
    for &(from, to) in fields {
        put(to, word(from));
    }
    record
}
