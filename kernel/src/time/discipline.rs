//! adjtimex(2), native 64-bit word offsets and modes from rust-lang libc
//! linux/gnu/{b64/mod.rs::timex,mod.rs}. Timeval occupies words 9 and 10.
use super::slew;

const FREQUENCY: u32 = 0x0002;
const TICK: u32 = 0x4000;
const SINGLESHOT: u32 = 0x8001;
const READ: u32 = 0xa001;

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

pub struct Discipline {
    pub base_ns: i128,
    pub start: u64,
    pub delta: i64,
    pub freq: i64,
    pub tick: i64,
    pub nominal: i64,
}

impl Discipline {
    pub fn new(nominal: i64) -> Self {
        Self {
            base_ns: 0,
            start: 0,
            delta: 0,
            freq: 0,
            tick: nominal,
            nominal,
        }
    }

    // Both supported timer frequencies divide a million. Combine in 2^-16 ppm.
    pub fn rate(&self) -> i64 {
        self.freq + (self.tick - self.nominal) * (1_000_000 / self.nominal) * 65536
    }

    pub fn correction(&self, now: u64) -> i64 {
        slew::correction(self.delta, now.saturating_sub(self.start), self.rate())
    }

    pub fn adjust(&mut self, tx: &mut [i64; 26], root: bool, now: u64) -> Result<(), u64> {
        let mode = tx[0] as u32;
        let remaining = self.delta - slew::applied(self.delta, now.saturating_sub(self.start));
        if mode != 0 && mode != READ {
            if !root {
                return Err(1);
            }
            if mode == SINGLESHOT {
                // Existing Breenix bound on a finite offset, in microseconds.
                if tx[1].unsigned_abs() > 1_000_000_000 {
                    return Err(22);
                }
            } else if mode & !(FREQUENCY | TICK) != 0
                || (mode & TICK != 0
                    && !(self.nominal * 9 / 10..=self.nominal * 11 / 10).contains(&tx[11]))
            {
                return Err(22);
            }
            // Rebase at the old rate. Carry just the outstanding portion of a finite slew.
            self.base_ns += i128::from(self.correction(now));
            self.start = now;
            self.delta = if mode == SINGLESHOT {
                tx[1] * 1000
            } else {
                remaining
            };
            if mode & FREQUENCY != 0 {
                self.freq = tx[2].clamp(-32_768_000, 32_768_000);
            }
            if mode & TICK != 0 {
                self.tick = tx[11];
            }
        }
        tx[1] = remaining / 1000;
        tx[2] = self.freq;
        tx[5] = 0; // No PLL, PPS or leap flags. SNTP synchronization lives in userland.
        tx[11] = self.tick;
        Ok(())
    }
}
