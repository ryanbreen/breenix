//! The state of a timerfd_create(2) timer: when it is due, how often it has
//! expired, and what a read takes. It keeps only times and works the rest out
//! from the clock at each look, so nothing runs while it waits. No lock and no
//! user memory, so a host test drives it.
use super::errno::{EAGAIN, ECANCELED, EINVAL};

/// timerfd_create(2) TFD_CLOEXEC and TFD_NONBLOCK, which are O_CLOEXEC and
/// O_NONBLOCK, and timerfd_settime(2)'s flags.
pub const TFD_CLOEXEC: u32 = 0o2000000;
pub const TFD_NONBLOCK: u32 = 0o4000;
pub const TFD_TIMER_ABSTIME: u32 = 1;
pub const TFD_TIMER_CANCEL_ON_SET: u32 = 2;

/// struct itimerspec: the interval's seconds and nanoseconds, then the value's.
pub type Itimerspec = [i64; 4];

const NS_PER_SEC: u64 = 1_000_000_000;

/// The clocks of timerfd_create(2).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Clock {
    Realtime,
    Monotonic,
    Boottime,
    RealtimeAlarm,
    BoottimeAlarm,
}

impl Clock {
    pub fn from_id(id: i32) -> Result<Self, i32> {
        Ok(match id {
            0 => Self::Realtime,
            1 => Self::Monotonic,
            7 => Self::Boottime,
            8 => Self::RealtimeAlarm,
            9 => Self::BoottimeAlarm,
            _ => return Err(EINVAL),
        })
    }

    pub fn id(self) -> i32 {
        match self {
            Self::Realtime => 0,
            Self::Monotonic => 1,
            Self::Boottime => 7,
            Self::RealtimeAlarm => 8,
            Self::BoottimeAlarm => 9,
        }
    }

    /// One that wakes a suspended machine, for which the caller needs
    /// CAP_WAKE_ALARM.
    pub fn is_alarm(self) -> bool {
        matches!(self, Self::RealtimeAlarm | Self::BoottimeAlarm)
    }

    fn is_wall(self) -> bool {
        matches!(self, Self::Realtime | Self::RealtimeAlarm)
    }
}

/// One look at the clocks, in nanoseconds, and how often the wall clock was set.
/// The machine is not suspended, so CLOCK_BOOTTIME is CLOCK_MONOTONIC.
#[derive(Clone, Copy)]
pub struct Now {
    pub monotonic: u64,
    pub wall: u64,
    pub wall_sets: u64,
}

/// When a waiter has to look again.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Wake {
    Never,
    Monotonic(u64),
    /// Of the wall clock, a set of which may bring it forward.
    Wall(u64),
}

pub struct Timer {
    clock: Clock,
    /// The flags of the last timerfd_settime(2).
    flags: u32,
    /// The first expiration that no read has taken yet. An absolute time of the
    /// wall clock, or else one of CLOCK_MONOTONIC: a set of the wall clock moves
    /// no relative timer (timerfd_create(2)).
    due: Option<u64>,
    on_wall: bool,
    /// Zero for a timer that expires once.
    interval: u64,
    /// How often the wall clock had been set when that was last told, for a
    /// timer that such a set cancels.
    wall_sets: Option<u64>,
    /// Settings and reads so far: each lets the next expiration be news to
    /// edge-triggered epoll.
    turns: u64,
}

impl Timer {
    pub fn new(clock: Clock) -> Self {
        Self { clock, flags: 0, due: None, on_wall: false, interval: 0, wall_sets: None, turns: 0 }
    }

    pub fn clock(&self) -> Clock {
        self.clock
    }

    pub fn flags(&self) -> u32 {
        self.flags
    }

    /// timerfd_settime(2): what the timer was set to, and `new` in its place.
    pub fn set(&mut self, flags: u32, new: &Itimerspec, now: &Now) -> Result<Itimerspec, i32> {
        if flags & !(TFD_TIMER_ABSTIME | TFD_TIMER_CANCEL_ON_SET) != 0 {
            return Err(EINVAL);
        }
        let interval = nanoseconds(new[0], new[1])?;
        let value = nanoseconds(new[2], new[3])?;
        let old = self.get(now);
        let absolute = flags & TFD_TIMER_ABSTIME != 0;
        self.on_wall = absolute && self.clock.is_wall();
        self.due = (value != 0).then(|| if absolute { value } else { now.monotonic.saturating_add(value) });
        self.interval = interval;
        self.wall_sets = (self.on_wall && flags & TFD_TIMER_CANCEL_ON_SET != 0).then_some(now.wall_sets);
        self.flags = flags;
        self.turns = self.turns.wrapping_add(1);
        Ok(old)
    }

    /// timerfd_gettime(2): the interval, and the time until the next expiration.
    pub fn get(&self, now: &Now) -> Itimerspec {
        let left = self.due.map_or(0, |due| {
            let at = self.at(now);
            match self.expirations(now) {
                0 => due - at,
                _ if self.interval == 0 => 0,
                expired => due.saturating_add(expired.saturating_mul(self.interval)).saturating_sub(at),
            }
        });
        let split = |time: u64| [(time / NS_PER_SEC) as i64, (time % NS_PER_SEC) as i64];
        let ([interval, interval_ns], [left, left_ns]) = (split(self.interval), split(left));
        [interval, interval_ns, left, left_ns]
    }

    fn at(&self, now: &Now) -> u64 {
        if self.on_wall { now.wall } else { now.monotonic }
    }

    /// The expirations that no read has taken yet.
    fn expirations(&self, now: &Now) -> u64 {
        let Some(late) = self.due.and_then(|due| self.at(now).checked_sub(due)) else { return 0 };
        late.checked_div(self.interval).unwrap_or(0) + 1
    }

    fn is_canceled(&self, now: &Now) -> bool {
        self.wall_sets.is_some_and(|sets| sets != now.wall_sets)
    }

    /// Whether a read has something to say.
    pub fn is_ready(&self, now: &Now) -> bool {
        self.is_canceled(now) || self.is_due(now)
    }

    pub fn is_due(&self, now: &Now) -> bool {
        self.due.is_some_and(|due| self.at(now) >= due)
    }

    /// A read: how often the timer has expired since it was set or read last.
    /// EAGAIN when it has not, and ECANCELED, once, when the wall clock was set.
    pub fn take(&mut self, now: &Now) -> Result<u64, i32> {
        if self.is_canceled(now) {
            self.wall_sets = Some(now.wall_sets);
            self.turns = self.turns.wrapping_add(1);
            return Err(ECANCELED);
        }
        let expired = self.expirations(now);
        if expired == 0 {
            return Err(EAGAIN);
        }
        self.due = self.due.filter(|_| self.interval != 0)
            .map(|due| due.saturating_add(expired.saturating_mul(self.interval)));
        self.turns = self.turns.wrapping_add(1);
        Ok(expired)
    }

    /// When `is_ready` turns true, if nothing else happens to the timer. Of one that
    /// is due already it is never: a wait for something else, for its other events or
    /// for its next edge, sleeps on.
    pub fn wake(&self, now: &Now) -> Wake {
        match self.due.filter(|_| !self.is_due(now)) {
            due if self.on_wall && self.wall_sets.is_some() => Wake::Wall(due.unwrap_or(u64::MAX)),
            Some(due) if self.on_wall => Wake::Wall(due),
            Some(due) => Wake::Monotonic(due),
            None => Wake::Never,
        }
    }

    /// A number that differs once there is news to read: the first expiration
    /// after each setting and each read, and each set of the wall clock that
    /// cancels. The expirations that follow an unread one are no news.
    pub fn changes(&self, now: &Now) -> u64 {
        let sets = self.wall_sets.map_or(0, |_| now.wall_sets);
        (self.turns.wrapping_add(sets) << 1) | u64::from(self.is_due(now))
    }
}

/// "The nanoseconds must be in the range 0 to 999,999,999", and no time is
/// negative. One past the clock's end is its end.
fn nanoseconds(seconds: i64, nanoseconds: i64) -> Result<u64, i32> {
    if seconds < 0 || !(0..NS_PER_SEC as i64).contains(&nanoseconds) {
        return Err(EINVAL);
    }
    Ok((seconds as u64).saturating_mul(NS_PER_SEC).saturating_add(nanoseconds as u64))
}
