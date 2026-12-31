//! Runtime carrier filtering after the port has negotiated a link.
//!
//! BMSR link status is latch-low; phy_status() already reads it twice (IEEE
//! 802.3 clause 22), so a latched drop is not taken for the current state.
//! A link that is lost has to negotiate again, which takes more than a second
//! (clause 28's break_link_timer alone is 1200-1500 ms). A reading without a link
//! that is followed within milliseconds by one with a link was therefore no loss
//! but a misreading, and look() does not count it. An MDIO failure supplies no
//! link observation. Three
//! successful down samples at the worker's >=1 s cadence span >=2 s, beyond
//! clause 28's 1200-1500 ms break_link_timer during autonegotiation restart.
//! This filters that transient, not an arbitrarily long negotiation. Up is
//! immediate; an unknown sample breaks the consecutive-down run.

pub const DOWN_SAMPLES: u8 = 3;
/// How many further readings a reading without a link needs, and the time
/// before each of them.
pub const CONFIRMATIONS: u8 = 4;
pub const CONFIRM_MS: u64 = 2;

/// One reading of the PHY.
#[derive(Clone, Copy)]
pub struct Reading {
    pub up: bool,
    /// The link was down at some time since the reading before.
    pub dropped: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sample {
    /// `dropped` as in `Reading`: the link may have another speed now.
    Up { dropped: bool },
    Down,
}

/// Take a sample by `read`, which waits by itself before it reads again.
pub fn look(mut read: impl FnMut() -> Result<Reading, &'static str>) -> Result<Sample, &'static str> {
    let mut dropped = false;
    for _ in 0..=CONFIRMATIONS {
        let reading = read()?;
        dropped |= reading.dropped;
        if reading.up {
            return Ok(Sample::Up { dropped });
        }
    }
    Ok(Sample::Down)
}

/// Whether the log tells of the `count`th of a kind of event: the 1st, the 2nd,
/// the 4th, the 8th, and so on, so that a frequent one does not fill it.
pub fn tell(count: u64) -> bool {
    count.is_power_of_two()
}

pub struct Carrier {
    pub up: bool,
    pub failures: u64,
    down: u8,
}

impl Carrier {
    pub const fn linked() -> Self {
        Self {
            up: true,
            failures: 0,
            down: 0,
        }
    }

    pub fn sample(&mut self, sample: Result<bool, &'static str>) {
        match sample {
            Err(_) => {
                self.failures = self.failures.saturating_add(1);
                self.down = 0;
            }
            Ok(up) => {
                self.failures = 0;
                self.down = if up { 0 } else { self.down.saturating_add(1) };
                if up || self.down >= DOWN_SAMPLES {
                    self.up = up;
                }
            }
        }
    }
}
