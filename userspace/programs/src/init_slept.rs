//! The wall clock after the computer slept. A virtual machine's processors stand still while its computer
//! sleeps, and so do both of Breenix's clocks, but QEMU's PL031 follows the computer's clock. PID 1
//! wakes once a second on such a machine, for nothing else would tell it, and counts the seconds that began on the PL031
//! (`RTC_UIE_ON`) and sets the wall clock forward by those that the monotonic clock missed. The
//! monotonic clock stays as it is. A program that sets either clock makes no such seconds.

const SECOND: u64 = 1_000_000_000;

/// The nanoseconds that the machine slept, if it did, when `began` seconds began on the clock in `awake`
/// nanoseconds. At most one more begins than is over, and a clock may be corrected by a little.
pub fn slept(began: u64, awake: u64) -> Option<u64> {
    began.saturating_mul(SECOND).checked_sub(awake).filter(|&missed| missed >= 2 * SECOND)
}

#[cfg(target_os = "breenix")]
pub struct Watch {
    clock: std::fs::File,
    looked: u64,
}
#[cfg(target_os = "breenix")]
impl Watch {
    /// None on a machine whose clock is no PL031: a PC that runs Breenix itself does not sleep.
    pub fn start() -> Option<Self> {
        use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
        const RTC_UIE_ON: u64 = 0x7003;
        const O_NONBLOCK: i32 = 0x800;
        extern "C" { fn ioctl(fd: i32, request: u64, arg: u64) -> i32; }
        if std::fs::read_to_string("/sys/class/rtc/rtc0/name").ok()?.trim() != "pl031" { return None; }
        let clock = std::fs::OpenOptions::new().read(true).custom_flags(O_NONBLOCK).open("/dev/rtc0").ok()?;
        // SAFETY: the request takes no memory, and `clock` is open.
        (unsafe { ioctl(clock.as_raw_fd(), RTC_UIE_ON, 0) } == 0).then(|| Self { clock, looked: now() })
    }

    /// How long until the next look is due.
    pub fn next_ms(&self) -> u64 {
        (self.looked + SECOND).saturating_sub(now()).div_ceil(1_000_000)
    }

    /// Set the wall clock right if the machine slept since the last look, and say for how many nanoseconds it did.
    pub fn look(&mut self) -> Option<u64> {
        use std::io::Read;
        let awake = now().saturating_sub(self.looked);
        if awake < SECOND { return None; }
        self.looked += awake;
        // The seconds are above the low byte. A read that finds none is an error.
        let mut counted = [0u8; 8];
        let began = self.clock.read(&mut counted).map_or(0, |_| u64::from_ne_bytes(counted) >> 8);
        let missed = slept(began, awake)?;
        let set = forward(missed);
        match &set {
            Ok(()) => print!("[init] the computer slept for {} s, and the clock is set\n", missed / SECOND),
            Err(e) => print!("[init] the computer slept for {} s, but the clock is not set: {}\n", missed / SECOND, e),
        }
        set.is_ok().then_some(missed)
    }
}

#[cfg(target_os = "breenix")]
fn now() -> u64 {
    libbreenix::time::now_monotonic().map_or(0, |t| t.as_nanos() as u64)
}

/// adjtimex(2) with ADJ_SETOFFSET and ADJ_NANO, one step that keeps what is known of the clock's rate.
#[cfg(target_os = "breenix")]
fn forward(ns: u64) -> Result<(), libbreenix::error::Error> {
    #[cfg(target_arch = "x86_64")]
    const ADJTIMEX: u64 = 159;
    #[cfg(target_arch = "aarch64")]
    const ADJTIMEX: u64 = 171;
    let mut timex = [0i64; 26];
    (timex[0], timex[9], timex[10]) = (0x2100, (ns / SECOND) as i64, (ns % SECOND) as i64);
    // SAFETY: the kernel reads and writes the 208 bytes of `timex`, which outlives the call.
    let ret = unsafe { libbreenix::syscall::raw::syscall1(ADJTIMEX, timex.as_mut_ptr() as u64) };
    libbreenix::error::Error::from_syscall(ret as i64).map(|_| ())
}
