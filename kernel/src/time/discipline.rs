//! The clock discipline of adjtimex(2): the modes, the status bits, the
//! ranges, and the return values are the manual page's (man-pages 6.20). Word
//! offsets in the 64-bit `struct timex` are those of rust-lang libc,
//! linux/gnu/{b64/mod.rs::timex,mod.rs}; an int fills the low half of its word.
//!
//! What the page leaves to the algorithm comes from RFC 5905: the loops' gains
//! (A.5.5.6) and the largest error, 16 s (MAXDISP). An offset drains at 500 ppm
//! (`clock_slew`), as for adjtime(3), and not exponentially, because the page
//! that programs read the clock from holds one finite slew. The loop's gain
//! allows for that.
use super::slew;

const OFFSET: u32 = 0x0001;
const FREQUENCY: u32 = 0x0002;
const MAXERROR: u32 = 0x0004;
const ESTERROR: u32 = 0x0008;
const STATUS: u32 = 0x0010;
const TIMECONST: u32 = 0x0020;
const TAI: u32 = 0x0080;
const SETOFFSET: u32 = 0x0100;
const MICRO: u32 = 0x1000;
const NANO: u32 = 0x2000;
const TICK: u32 = 0x4000;
const SINGLESHOT: u32 = 0x8001;
pub const READ: u32 = 0xa001;
const MODES: u32 = OFFSET | FREQUENCY | MAXERROR | ESTERROR | STATUS | TIMECONST | TAI | SETOFFSET
    | MICRO | NANO | TICK;

const STA_PLL: i32 = 0x0001;
const STA_PPSFREQ: i32 = 0x0002;
const STA_PPSTIME: i32 = 0x0004;
const STA_FLL: i32 = 0x0008;
const STA_INS: i32 = 0x0010;
const STA_DEL: i32 = 0x0020;
const STA_UNSYNC: i32 = 0x0040;
const STA_FREQHOLD: i32 = 0x0080;
const STA_NANO: i32 = 0x2000;
const STA_MODE: i32 = 0x4000;
/// The bits that a caller sets. The page has the others ignored without a word.
const STA_SETTABLE: i32 = STA_PLL | STA_PPSFREQ | STA_PPSTIME | STA_FLL | STA_INS | STA_DEL
    | STA_UNSYNC | STA_FREQHOLD;
const STA_ALL: i32 = 0xffff;

const TIME_OK: i64 = 0;
const TIME_INS: i64 = 1;
const TIME_DEL: i64 = 2;
const TIME_OOP: i64 = 3;
const TIME_WAIT: i64 = 4;
const TIME_ERROR: i64 = 5;

const EPERM: u64 = 1;
const EINVAL: u64 = 22;

const SECOND: i128 = 1_000_000_000;
const DAY: i64 = 86_400;
/// Microseconds in a tick of USER_HZ, 100 a second: the page's 900000/HZ to
/// 1100000/HZ is a tenth either way. The machine's own timer is another matter.
const NOMINAL_TICK: i64 = 10_000;
/// 500 ppm in 2^-16 ppm: the most that a frequency may be, and the tolerance.
const MAX_FREQUENCY: i64 = 32_768_000;
/// RFC 5905's MAXDISP, in microseconds: a clock this wrong is not synchronized.
const MAX_ERROR: i64 = 16_000_000;
/// The loops' interval as a power of two in seconds (RFC 5905: MINPOLL, MAXPOLL).
const MIN_POLL: i64 = 6;
const MAX_POLL: i64 = 17;

/// Both clocks and the correction parameters from one wall sequence.
pub struct WallSample {
    pub monotonic: u64,
    pub base_ns: i128,
    pub start: u64,
    pub delta: i64,
    pub rate: i64,
}

impl WallSample {
    fn at(&self, mono: u64) -> i128 {
        self.base_ns + i128::from(mono)
            + i128::from(slew::correction(self.delta, mono.saturating_sub(self.start), self.rate))
    }

    pub fn realtime(&self) -> i128 {
        self.at(self.monotonic)
    }

    /// Invert the two linear segments from the same origin as correction().
    pub fn wake_ns(&self, deadline: i128) -> u64 {
        let unscaled = deadline - self.base_ns;
        if (self.rate == 0 && self.delta == 0) || unscaled <= i128::from(self.start) {
            return unscaled.clamp(self.monotonic.into(), u64::MAX.into()) as u64;
        }
        const UNIT: i128 = 65_536_000_000; // One second per second in 2^-16 ppm.
        let speed = UNIT + i128::from(self.rate);
        let delta = i128::from(self.delta);
        let during = speed + delta.signum() * (UNIT / 2000);
        // A timespec can exceed the scheduler horizon even at twice nominal speed.
        let target = (unscaled - i128::from(self.start)).min(2 * i128::from(u64::MAX)) * UNIT;
        let elapsed = if target < delta.abs() * 2000 * during {
            target / during
        } else {
            (target - delta * UNIT) / speed
        };
        let mut wake = (i128::from(self.start) + elapsed)
            .clamp(self.monotonic.into(), u64::MAX.into()) as u64;
        // Drift and slew truncate separately (<2 ns combined, speed >= 0.899).
        // Resolve that rounding against the actual clock at the boundary.
        while wake > self.monotonic && self.at(wake - 1) >= deadline {
            wake -= 1;
        }
        while wake < u64::MAX && self.at(wake) < deadline {
            wake += 1;
        }
        wake
    }
}

/// Where the clock is with a leap second that STA_INS or STA_DEL asked for.
#[derive(Clone, Copy, PartialEq)]
enum Leap {
    None,
    /// The day's last second runs again: 23:59:60.
    Inserting,
    Done,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Discipline {
    /// Real time at monotonic 0 with no correction, in nanoseconds since the epoch.
    pub base_ns: i128,
    /// The monotonic time that the slew and the rate count from.
    pub start: u64,
    pub delta: i64,
    /// Whether the slew is an ADJ_OFFSET_SINGLESHOT and not an offset for the loop.
    single: bool,
    freq: i64,
    tick: i64,
    status: i32,
    poll: i64,
    pub(super) tai: i32,
    /// The maximum error when it was set, in microseconds, and the monotonic time of that.
    error: (i64, u64),
    estimated: i64,
    /// The monotonic time of the last offset for the loop.
    updated: Option<u64>,
    leap: Leap,
    /// The UTC midnight, in seconds since the epoch, that the next leap second comes at.
    midnight: i64,
}

/// Whether a call asks for more than the clock's state.
pub fn changes(tx: &[i64; 26]) -> bool {
    !matches!(tx[0] as u32, 0 | READ)
}

/// Whether a call asks for a leap second.
pub fn asks_leap(tx: &[i64; 26]) -> bool {
    tx[0] as u32 & STATUS != 0 && tx[5] as i32 & (STA_INS | STA_DEL) != 0
}

impl Discipline {
    pub const fn new() -> Self {
        Self {
            base_ns: 0,
            start: 0,
            delta: 0,
            single: false,
            freq: 0,
            tick: NOMINAL_TICK,
            status: STA_UNSYNC,
            poll: MIN_POLL,
            tai: 0,
            error: (MAX_ERROR, 0),
            estimated: MAX_ERROR,
            updated: None,
            leap: Leap::None,
            midnight: 0,
        }
    }

    /// The clock's rate, in 2^-16 ppm. One microsecond in a tick is 100 ppm.
    pub fn rate(&self) -> i64 {
        self.freq + (self.tick - NOMINAL_TICK) * 100 * 65536
    }

    pub fn correction(&self, now: u64) -> i64 {
        slew::correction(self.delta, now.saturating_sub(self.start), self.rate())
    }

    fn wall(&self, now: u64) -> i128 {
        self.base_ns + i128::from(now) + i128::from(self.correction(now))
    }

    /// Set real time. Nothing that was known of the clock's error holds for the new time.
    pub fn set(&mut self, wall_ns: i128, now: u64) {
        self.base_ns = wall_ns - i128::from(now);
        self.start = now;
        self.delta = 0;
        self.status |= STA_UNSYNC;
        self.error = (MAX_ERROR, now);
        self.estimated = MAX_ERROR;
        self.updated = None;
        self.moved(now);
    }

    /// Start from a clock that counts only seconds and showed `second` at the
    /// monotonic time `read`. On average that second was half over.
    pub fn start_at(&mut self, second: u64, read: u64, now: u64) {
        let then = i128::from(second) * SECOND + SECOND / 2;
        self.set(then + i128::from(now) - i128::from(read), now);
    }

    /// After a step: the leap second belongs to the end of the day that it is now.
    fn moved(&mut self, now: u64) {
        self.midnight = (self.wall(now).div_euclid(SECOND * i128::from(DAY)) as i64 + 1) * DAY;
        if self.leap == Leap::Inserting {
            self.leap = Leap::Done;
        }
    }

    /// The maximum error, which grows by the tolerance (RFC 5905's PHI, here 500 ppm).
    fn max_error(&self, now: u64) -> i64 {
        let grown = (now.saturating_sub(self.error.1) / 2_000_000) as i64;
        self.error.0.saturating_add(grown).min(MAX_ERROR)
    }

    /// The status bits as they read now.
    fn bits(&self, now: u64) -> i32 {
        let mode = if self.status & STA_FLL != 0 { STA_MODE } else { 0 };
        let lost = if self.max_error(now) >= MAX_ERROR { STA_UNSYNC } else { 0 };
        self.status | mode | lost
    }

    /// What adjtimex(2) returns. No pulse-per-second signal is ever present here.
    fn state(&self, now: u64) -> i64 {
        if self.bits(now) & (STA_UNSYNC | STA_PPSFREQ | STA_PPSTIME) != 0 {
            return TIME_ERROR;
        }
        match self.leap {
            Leap::Inserting => TIME_OOP,
            Leap::Done => TIME_WAIT,
            Leap::None if self.status & STA_INS != 0 => TIME_INS,
            Leap::None if self.status & STA_DEL != 0 => TIME_DEL,
            Leap::None => TIME_OK,
        }
    }

    /// adjtimex(2): apply the modes in word 0, fill in the record, and give the
    /// clock's state. A refused call changes nothing.
    pub fn adjust(&mut self, tx: &mut [i64; 26], root: bool, now: u64) -> Result<i64, u64> {
        let mode = tx[0] as u32;
        if changes(tx) {
            if !root {
                return Err(EPERM);
            }
            let mut next = *self;
            next.apply(mode, tx, now)?;
            // The outstanding part of a slew that this call replaces, for adjtime(3).
            let replaced = self.single_shot(now);
            *self = next;
            if mode == SINGLESHOT {
                self.fill(tx, now);
                tx[1] = replaced / 1000;
                return Ok(self.state(now));
            }
        }
        self.fill(tx, now);
        if mode == READ {
            tx[1] = self.single_shot(now) / 1000;
        }
        Ok(self.state(now))
    }

    /// What is left of an ADJ_OFFSET_SINGLESHOT.
    fn single_shot(&self, now: u64) -> i64 {
        if self.single { self.remaining(now) } else { 0 }
    }

    fn remaining(&self, now: u64) -> i64 {
        self.delta - slew::applied(self.delta, now.saturating_sub(self.start))
    }

    fn fill(&self, tx: &mut [i64; 26], now: u64) {
        let unit = if self.status & STA_NANO != 0 { 1 } else { 1000 };
        let wall = self.wall(now);
        tx[1] = self.remaining(now) / unit;
        tx[2] = self.freq;
        tx[3] = self.max_error(now);
        tx[4] = self.estimated;
        tx[5] = self.bits(now).into();
        tx[6] = self.poll;
        tx[7] = 1;
        tx[8] = MAX_FREQUENCY;
        tx[9] = wall.div_euclid(SECOND) as i64;
        tx[10] = wall.rem_euclid(SECOND) as i64 / unit;
        tx[11] = self.tick;
        // No pulse-per-second source: its frequency, jitter, and counts are all 0.
        tx[12..20].fill(0);
        tx[20] = self.tai.into();
    }

    fn apply(&mut self, mode: u32, tx: &[i64; 26], now: u64) -> Result<(), u64> {
        // Count from now at the old rate, with only the rest of a slew in progress.
        let remaining = self.remaining(now);
        self.base_ns += i128::from(self.correction(now));
        self.start = now;
        self.delta = remaining;
        if mode == SINGLESHOT {
            // Existing Breenix bound on a finite offset, in microseconds.
            if tx[1].unsigned_abs() > 1_000_000_000 {
                return Err(EINVAL);
            }
            self.delta = tx[1] * 1000;
            self.single = true;
            return Ok(());
        }
        if mode & !MODES != 0 || mode & (MICRO | NANO) == MICRO | NANO {
            return Err(EINVAL);
        }
        // The resolution, the status, and the time constant say how to take the offset.
        if mode & NANO != 0 {
            self.status |= STA_NANO;
        }
        if mode & MICRO != 0 {
            self.status &= !STA_NANO;
        }
        if mode & STATUS != 0 {
            let status = tx[5] as i32;
            if status & !STA_ALL != 0 {
                return Err(EINVAL);
            }
            let before = self.status;
            self.status = before & !STA_SETTABLE | status & STA_SETTABLE;
            if self.status & (STA_INS | STA_DEL) == 0 {
                self.leap = Leap::None;
            } else if before & (STA_INS | STA_DEL) == 0 {
                self.moved(now);
            }
            if before & STA_PLL == 0 {
                self.updated = None; // The loop starts with its first offset.
            }
        }
        if mode & MAXERROR != 0 {
            self.error = (tx[3].clamp(0, MAX_ERROR), now);
        }
        if mode & ESTERROR != 0 {
            self.estimated = tx[4].clamp(0, MAX_ERROR);
        }
        if mode & TIMECONST != 0 {
            let more = if self.status & STA_NANO != 0 { 0 } else { 4 };
            self.poll = tx[6].saturating_add(more).clamp(0, MAX_POLL);
        }
        if mode & TAI != 0 {
            self.tai = i32::try_from(tx[6]).map_err(|_| EINVAL)?;
        }
        if mode & TICK != 0 {
            if !(NOMINAL_TICK * 9 / 10..=NOMINAL_TICK * 11 / 10).contains(&tx[11]) {
                return Err(EINVAL);
            }
            self.tick = tx[11];
        }
        if mode & FREQUENCY != 0 {
            self.freq = tx[2].clamp(-MAX_FREQUENCY, MAX_FREQUENCY);
        }
        if mode & OFFSET != 0 && self.status & STA_PLL != 0 {
            let unit = if self.status & STA_NANO != 0 { 1 } else { 1000 };
            let limit = 500_000_000;
            self.discipline(tx[1].saturating_mul(unit).clamp(-limit, limit), remaining, now);
        }
        if mode & SETOFFSET != 0 {
            let nanoseconds = mode & NANO != 0 || tx[5] as i32 & STA_NANO != 0;
            let (unit, parts) = if nanoseconds { (1, 1_000_000_000) } else { (1000, 1_000_000) };
            if !(0..parts).contains(&tx[10]) {
                return Err(EINVAL);
            }
            self.base_ns += i128::from(tx[9]) * SECOND + i128::from(tx[10] * unit);
            // The times that clock_settime(2) takes.
            if !(0..=i128::from(i64::MAX)).contains(&self.wall(now)) {
                return Err(EINVAL);
            }
            self.moved(now);
        }
        Ok(())
    }

    /// One offset for the loop, in nanoseconds; `residue` is what was left of the
    /// one before. RFC 5905, A.5.5.6: with tau seconds from one offset to the
    /// next, the phase-locked loop adds offset * min(mu, tau) / (4 * PLL * tau)^2
    /// to the frequency, and the frequency-locked one what the offset changed by,
    /// over max(mu, ALLAN) and max(FLL - poll, AVG).
    ///
    /// The PLL there is 16 and not the RFC's printed 65536. RFC 1589, 5.1, gives
    /// the loop a time constant of about 900 s for offsets 64 s apart: PLL * tau
    /// is 1024 s with 16, and 48 days with 65536.
    ///
    /// The RFC's loop drains an offset with that time constant, so a frequency that
    /// is wrong by some amount leaves an offset of that times PLL * tau. Here an
    /// offset is gone by the next one, and leaves that times tau. The gain has the
    /// missing PLL, which makes the frequency settle as fast as the RFC's does.
    fn discipline(&mut self, offset: i64, residue: i64, now: u64) {
        const PLL: i128 = 16;
        const ALLAN: i128 = 1500;
        const FLL: i64 = MAX_POLL + 1;
        const AVG: i64 = 4;
        // 2^-16 ppm of a rate that is given in nanoseconds per second.
        const SCALE: (i128, i128) = (65536, 1000);
        self.delta = offset;
        self.single = false;
        let Some(last) = self.updated.replace(now) else { return };
        if self.status & STA_FREQHOLD != 0 {
            return;
        }
        let mu = i128::from(now.saturating_sub(last)); // Nanoseconds.
        let change = if self.status & STA_FLL != 0 {
            let span = mu.max(ALLAN * SECOND) * i128::from((FLL - self.poll).max(AVG));
            i128::from(offset - residue) * SCALE.0 * SECOND / (span * SCALE.1)
        } else {
            let tau = 1i128 << self.poll;
            let gain = (4 * PLL * tau) * (4 * PLL * tau);
            i128::from(offset) * PLL * mu.min(tau * SECOND) * SCALE.0 / (gain * SECOND * SCALE.1)
        };
        self.freq = (i128::from(self.freq) + change)
            .clamp(-i128::from(MAX_FREQUENCY), i128::from(MAX_FREQUENCY)) as i64;
    }

    /// Whether a leap second is asked for.
    pub fn leaps(&self) -> bool {
        self.status & (STA_INS | STA_DEL) != 0
    }

    /// Insert or delete the day's leap second when its time has come. Says whether
    /// the clock was stepped, and how many nanoseconds are left until there is
    /// something to do again, or nothing when no leap second is asked for. An
    /// inserted one repeats 23:59:59, since POSIX time has no 23:59:60, and a
    /// deleted one skips it.
    pub fn leap(&mut self, now: u64) -> (bool, Option<u64>) {
        if !self.leaps() {
            return (false, None);
        }
        let wall = self.wall(now);
        let midnight = i128::from(self.midnight) * SECOND;
        let mut stepped = false;
        if self.leap == Leap::Inserting {
            if wall >= midnight {
                self.leap = Leap::Done;
                self.midnight += DAY;
            }
        } else if self.status & STA_INS != 0 {
            if wall >= midnight {
                self.base_ns -= SECOND;
                self.tai += 1;
                self.leap = Leap::Inserting;
                stepped = true;
            }
        } else if wall >= midnight - SECOND {
            self.base_ns += SECOND;
            self.tai -= 1;
            self.leap = Leap::Done;
            self.midnight += DAY;
            stepped = true;
        }
        let early = if self.status & STA_INS != 0 { 0 } else { SECOND };
        let left = i128::from(self.midnight) * SECOND - early - self.wall(now);
        (stepped, Some(left.clamp(0, i128::from(u64::MAX)) as u64))
    }
}
