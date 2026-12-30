//! What the time client does with a server's answer: whether to believe it, whether to
//! step the clock or slew it, and how much faster or slower the clock has to run.
//!
//! The rate comes from two answers and the time between them on CLOCK_MONOTONIC_RAW,
//! which no correction touches. So it is the whole error of the rate that the kernel
//! counts with, whatever was slewed, stepped, or set in between, and the kernel's own
//! repair of its rate at boot is simply a smaller error to find.
use std::net::IpAddr;

/// adjtimex(2)'s largest frequency, in parts per million.
pub const MOST: f64 = 500.0;
/// The offset, in nanoseconds, from which the clock is stepped. The kernel slews at
/// 500 ppm, so a smaller one is gone in less than 800 seconds.
pub const STEP: i64 = 400_000_000;
/// What a boot's first answer may differ from a clock that was set from the battery
/// clock's whole seconds.
const BATTERY: i64 = 2_000_000_000;
/// How far the rate may be from the known one, in ppm, for an answer to be believed at once.
const DOUBT: f64 = 15.0;
/// The error of a rate that nothing is known of, and of one from an earlier boot. All of
/// these errors are standard deviations, in ppm.
const UNKNOWN: f64 = MOST / 3.0;
const SAVED: f64 = 5.0;
/// How far a rate wanders in an hour, mostly with the temperature.
const WANDER: f64 = 0.5;
/// The shortest time to measure a rate over, in nanoseconds.
const SHORTEST: f64 = 600e9;
/// What a counter that nothing is known of may be wrong by, in ppm, for a second answer to
/// agree with one that did not fit. Each further one may find it that much more wrong, so the
/// answers of a good server agree in the end.
const BAD: f64 = 1000.0;
/// How long an answer that did not fit waits for another one to agree, in nanoseconds: until
/// each server was asked again, even if some do not answer.
const RECENT: f64 = 180e9;

/// Where the clock was at a moment. Whoever sets it, however that is done, moves it further than
/// any correction does, and that shows at the next look.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Seen {
    /// How far the clock was ahead of CLOCK_MONOTONIC_RAW, and what that was, in nanoseconds.
    pub ahead: i128,
    pub raw: u64,
}

impl Seen {
    /// What two readings can differ by.
    const APART: i128 = 100_000_000;
    /// The most that a time without corrections explains. Further away, a new beginning is right
    /// whoever moved it.
    const FAR: i128 = 60_000_000_000;

    /// Whether somebody set the clock between this look and a later one. The kernel's own
    /// corrections are a rate and a slew of 500 ppm each at most.
    pub fn was_set(&self, later: &Self) -> bool {
        let corrected = i128::from(later.raw.saturating_sub(self.raw)) / 1000;
        (later.ahead - self.ahead).abs() > corrected.min(Self::FAR) + Self::APART
    }
}

/// One server's answer to one question.
#[derive(Clone, Copy)]
pub struct Answer {
    /// CLOCK_MONOTONIC_RAW when the question went out, in nanoseconds.
    pub raw: u64,
    /// How far the server's time was ahead of `raw`, in nanoseconds.
    pub lead: i128,
    /// How far it was ahead of the clock.
    pub offset: i64,
    pub server: IpAddr,
    /// The bound on the offset's error from the way to the server alone.
    pub path: i64,
    /// The bound on its error against true time (RFC 5905's root distance).
    pub distance: i64,
}

impl Answer {
    /// How far the times of two answers can be apart when both are good. What is wrong with
    /// one server's own time is in both of its answers.
    fn apart(&self, other: &Self) -> f64 {
        let error = |answer: &Self| if self.server == other.server { answer.path } else { answer.distance };
        (error(self) as f64 + error(other) as f64).max(100_000.0)
    }

    /// Whether this answer is where `earlier` and a rate say, which may be wrong by `doubt` ppm.
    fn agrees(&self, earlier: &Self, rate: f64, doubt: f64) -> bool {
        let elapsed = self.since(earlier);
        let miss = (self.lead - earlier.lead) as f64 - elapsed * rate / 1e6;
        miss.abs() <= self.apart(earlier) + elapsed * doubt / 1e6
    }

    fn since(&self, earlier: &Self) -> f64 {
        self.raw.saturating_sub(earlier.raw) as f64
    }
}

/// What the client knows of the clock.
pub struct Rate {
    /// How much faster the clock has to run than the kernel's counter, in ppm. It can be
    /// more than the kernel takes.
    ppm: f64,
    spread: f64,
    last: Option<Answer>,
    /// The answers of the last minutes that did not fit.
    odd: Vec<Answer>,
    /// What the last answers measured, if it was not the known rate.
    other: Option<f64>,
}

/// How to correct the clock by a believed answer's offset.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Correction {
    Step,
    Slew,
}

impl Rate {
    /// `saved` is an earlier boot's rate. `running` is what the kernel has now.
    pub fn new(saved: Option<f64>, running: f64) -> Self {
        let spread = if saved.is_some() { SAVED } else { UNKNOWN };
        let ppm = saved.unwrap_or(running).clamp(-MOST, MOST);
        Self { ppm, spread, last: None, odd: Vec::new(), other: None }
    }

    /// The rate to set, which is at most what the kernel takes.
    pub fn ppm(&self) -> f64 {
        self.ppm.clamp(-MOST, MOST)
    }

    /// Whether the rate is known well enough to start the next boot with it.
    pub fn is_known(&self) -> bool {
        self.spread < SAVED
    }

    /// Judge an answer. `first` is whether nothing has set the clock in this boot. None: it does not
    /// fit what is known, and no other answer agrees with it yet.
    pub fn judge(&mut self, answer: Answer, first: bool) -> Option<Correction> {
        let fits = match &self.last {
            Some(last) => answer.agrees(last, self.ppm, DOUBT),
            None => answer.offset.abs() < if first { BATTERY } else { STEP },
        };
        self.odd.retain(|odd| answer.since(odd) < RECENT);
        let doubt = BAD * self.odd.len() as f64;
        if !fits && !self.odd.iter().any(|odd| answer.agrees(odd, self.ppm, doubt)) {
            self.odd.push(answer);
            return None;
        }
        self.odd.clear();
        self.learn(answer);
        // A boot's first correction is a step. Little has read the clock by then.
        Some(if first || answer.offset.abs() >= STEP { Correction::Step } else { Correction::Slew })
    }

    fn learn(&mut self, answer: Answer) {
        let Some(last) = self.last else {
            self.last = Some(answer);
            return;
        };
        let elapsed = answer.since(&last);
        let millionth = elapsed.max(1.0) / 1e6;
        let measured = (answer.lead - last.lead) as f64 / millionth;
        let miss = measured - self.ppm;
        // The bounds of an answer's error are about three of its standard deviations.
        let noise = answer.apart(&last) / 3.0 / millionth;
        let grown = self.spread.powi(2) + WANDER.powi(2) * elapsed / 3600e9;
        if miss.powi(2) > 9.0 * (grown + noise.powi(2)) {
            // Time itself jumped, as when a virtual machine was stopped, or the rate is
            // another one now. The next hour tells: a jump does not come again, and another
            // rate does, however far it is from the known one.
            let other = self.other.take().filter(|_| elapsed >= SHORTEST);
            if other.is_some_and(|rate| answer.agrees(&last, rate, DOUBT)) {
                self.ppm = measured;
                self.spread = noise;
            } else {
                self.other = (elapsed >= SHORTEST).then_some(measured);
            }
            self.last = Some(answer);
        } else if elapsed >= SHORTEST {
            // A Kalman filter of one number.
            let weight = grown / (grown + noise.powi(2));
            self.ppm += weight * miss;
            self.spread = (grown * (1.0 - weight)).sqrt();
            self.other = None;
            self.last = Some(answer);
        }
    }
}

/// The file that keeps the rate for the next boot: the rate in ppm, as in ntpd's drift
/// file, and the counter's frequency in MHz that the kernel used, where it names one.
pub fn to_file(ppm: f64, counter: Option<f64>) -> String {
    match counter {
        Some(mhz) => format!("{ppm:.3} {mhz:.3}\n"),
        None => format!("{ppm:.3}\n"),
    }
}

/// The rate for a kernel that counts with the frequency `counter` now. It may have
/// measured another one than at the last boot, and then the rate's error differs by that.
pub fn from_file(text: &str, counter: Option<f64>) -> Option<f64> {
    let numbers = text.split_whitespace().map(|word| word.parse().ok().filter(|n: &f64| n.is_finite()));
    let numbers: Vec<f64> = numbers.collect::<Option<_>>()?;
    let ppm = match (numbers[..].first()?, numbers.get(1), counter) {
        (ppm, Some(then), Some(now)) if *then > 0.0 => ppm + (now / then - 1.0) * 1e6,
        (ppm, ..) => *ppm,
    };
    (ppm.abs() <= MOST).then_some(ppm)
}
