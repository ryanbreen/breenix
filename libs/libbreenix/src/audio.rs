//! Playing sound through `/dev/sound` (`docs/devices/sound.md`).

use crate::error::Error;
use crate::syscall::{nr, raw};
use crate::types::{Fd, OwnedFd};
use crate::{fs, io};

/// Audio sample rate (Hz)
pub const SAMPLE_RATE: u32 = 48_000;

/// Number of audio channels (stereo)
pub const CHANNELS: u32 = 2;

/// The clock that `KDMKTONE` counts a wave in, in Hertz (ioctl_console(2)).
const TONE_CLOCK: u32 = 1_193_182;
const KDMKTONE: u64 = 0x4b30;

/// One open `/dev/sound`: a voice of its own, mixed with every other. What it
/// has not played yet goes with it, so `drain` it first to hear the end.
pub struct Output(OwnedFd);

impl Output {
    /// Open the device. `write` waits for room, which paces a thread that only
    /// plays.
    pub fn open() -> Result<Self, Error> {
        Self::with(0)
    }

    /// Open the device so that `write` takes what fits and never waits.
    pub fn open_nonblocking() -> Result<Self, Error> {
        Self::with(io::status_flags::O_NONBLOCK as u32)
    }

    fn with(flags: u32) -> Result<Self, Error> {
        fs::open("/dev/sound", fs::O_WRONLY | io::status_flags::O_CLOEXEC as u32 | flags).map(OwnedFd::new).map(Self)
    }

    /// The descriptor, which poll says has room for more.
    pub fn fd(&self) -> Fd {
        self.0.fd()
    }

    /// Play samples after those already written: left, right, and so on.
    /// Returns how many were taken.
    pub fn write(&self, samples: &[i16]) -> Result<usize, Error> {
        // SAFETY: any initialized samples may be read as bytes.
        let bytes = unsafe { core::slice::from_raw_parts(samples.as_ptr().cast(), core::mem::size_of_val(samples)) };
        fs::write(self.fd(), bytes).map(|taken| taken / 2)
    }

    /// Play a soft tone, along with any samples. It never waits, and a new tone
    /// takes the place of the last.
    pub fn tone(&self, hertz: u32, milliseconds: u16) -> Result<(), Error> {
        let clocks = TONE_CLOCK.checked_div(hertz).unwrap_or(0).min(0xffff);
        let argument = u64::from(milliseconds) << 16 | u64::from(clocks);
        // SAFETY: the request takes its argument by value.
        let ret = unsafe { raw::syscall3(nr::IOCTL, self.fd().raw(), KDMKTONE, argument) };
        Error::from_syscall(ret as i64).map(|_| ())
    }

    /// Wait until all that was written is on its way to the speaker.
    pub fn drain(&self) -> Result<(), Error> {
        // SAFETY: fsync takes no pointer.
        let ret = unsafe { raw::syscall1(nr::FSYNC, self.fd().raw()) };
        Error::from_syscall(ret as i64).map(|_| ())
    }
}
