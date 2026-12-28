//! The pause before what the graphics refused is tried again.

use std::time::{Duration, Instant};

/// How long to leave a refused frame before the next try: a display period at first, twice as
/// long after each further refusal, and a second at most. A frame that reaches the screen
/// begins again.
#[derive(Clone, Copy, Debug, Default)]
pub struct Pace {
    streak: u32,
    due: Option<Instant>,
}

impl Pace {
    const FIRST: Duration = Duration::from_millis(16);
    const LONGEST: Duration = Duration::from_secs(1);

    /// A try was refused. Whether it is the first since one worked, for one line in a log.
    pub fn refused(&mut self) -> bool {
        self.refused_at(Instant::now())
    }

    fn refused_at(&mut self, now: Instant) -> bool {
        let pause = (Self::FIRST * (1 << self.streak.min(6))).min(Self::LONGEST);
        self.due = Some(now + pause);
        self.streak += 1;
        self.streak == 1
    }

    /// A try worked.
    pub fn worked(&mut self) {
        *self = Self::default();
    }

    /// What is left of the pause.
    pub fn left(&self) -> Duration {
        self.left_at(Instant::now())
    }

    fn left_at(&self, now: Instant) -> Duration {
        self.due.map_or(Duration::ZERO, |due| due.saturating_duration_since(now))
    }

    /// Wait out the pause.
    pub fn wait(&self) {
        std::thread::sleep(self.left());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn six_hours_of_refusals_are_tried_about_once_a_second() {
        let (began, mut pace) = (Instant::now(), Pace::default());
        assert_eq!(pace.left_at(began), Duration::ZERO, "the first try waits for nothing");
        let (mut now, mut tries) = (began, 0);
        while now < began + Duration::from_secs(6 * 3600) {
            assert_eq!(pace.refused_at(now), tries == 0);
            tries += 1;
            assert!(pace.left_at(now) >= Pace::FIRST);
            now += pace.left_at(now);
        }
        assert!((21_600..21_610).contains(&tries), "{tries} tries");
        pace.worked();
        assert!(pace.left_at(now).is_zero() && pace.refused_at(now));
        assert_eq!(pace.left_at(now), Pace::FIRST);
    }
}
