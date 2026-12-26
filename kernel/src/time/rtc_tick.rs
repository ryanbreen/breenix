//! The hardware clock's interrupts, rtc(4). RTC_UIE_ON on `/dev/rtc0` makes the
//! device readable at each new second, until RTC_UIE_OFF or the last close, and an
//! alarm that is on makes it readable when it matches.
//!
//! Breenix takes no interrupt from the clock. A reader that waits looks at the
//! clock each millisecond instead, and nobody looks when nobody waits. What one
//! open of the device has counted is one word of its open file description: the
//! top bit says that counting is on, the next 23 count the updates since the last
//! read, and the low 40 have the number of the last update seen.
//!
//! An update's number is the clock's second, less what setting the clock has added
//! to it. So it goes up by one at each update, whatever the clock is set to and
//! however long nobody looked.
//!
//! The alarm is the clock's and not the open's, so its matches since the boot are
//! counted once for all (`rtc::look_at_alarm`). Another word of the description,
//! `told`, has how many of them its readers know of.
use crate::sync::IrqSpinLock;
use core::sync::atomic::{AtomicU64, Ordering};

const ON: u64 = 1 << 63;
const NUMBER_BITS: u32 = 40;
const NUMBER: u64 = (1 << NUMBER_BITS) - 1;
const MOST: u64 = (1 << 23) - 1;
/// linux/rtc.h's RTC_IRQF, RTC_UF, and RTC_AF: the low byte of what read(2) gives.
const INTERRUPT: u64 = 0x80;
const UPDATE: u64 = 0x10;
const MATCH: u64 = 0x20;

const EAGAIN: u64 = 11;
const EINVAL: u64 = 22;

/// What setting the clock has added to it, in seconds. It is held from a look at
/// the clock until what the look found is stored, so that looks are stored in the
/// order in which they were made.
static SET_BY: IrqSpinLock<u64> = IrqSpinLock::new(0);

/// Give `f` the number of the clock's last update. None while the clock could be in one.
fn look<T>(f: impl FnOnce(u64) -> T) -> Option<T> {
    let set_by = SET_BY.lock();
    super::rtc::glance().map(|now| f(now.wrapping_sub(*set_by) & NUMBER))
}

/// Set the clock to the second `to` with `write`, which is no update. None, and
/// nothing is written, while the clock could be in one.
pub fn set_clock(to: u64, write: impl FnOnce()) -> Option<()> {
    let mut set_by = SET_BY.lock();
    let before = super::rtc::glance()?;
    write();
    *set_by = set_by.wrapping_add(to).wrapping_sub(before);
    Some(())
}

/// Count from now on. None, and nothing changes, while the clock could be in an update.
pub fn start(word: &AtomicU64) -> Option<()> {
    look(|now| word.store(ON | now, Ordering::Release))
}

pub fn stop(word: &AtomicU64) {
    word.store(0, Ordering::Release);
}

/// How often the alarm has matched since the boot.
static MATCHES: AtomicU64 = AtomicU64::new(0);

/// The alarm has matched once more.
pub fn alarm_matched() {
    MATCHES.fetch_add(1, Ordering::AcqRel);
}

/// A new open is told of the matches from now on.
pub fn open(told: &AtomicU64) {
    super::rtc::look_at_alarm();
    told.store(MATCHES.load(Ordering::Acquire), Ordering::Release);
}

/// How many of the first `matches` the readers do not know of, which they now do.
/// `told` never goes back: another reader can have been told of later ones.
pub fn tell(told: &AtomicU64, matches: u64) -> u64 {
    matches.saturating_sub(told.fetch_max(matches, Ordering::AcqRel))
}

fn is_on(word: &AtomicU64) -> bool {
    word.load(Ordering::Acquire) & ON != 0
}

/// The word once update `now` has come. A clock that something else set back, as
/// the host of a virtual machine can, interrupts once.
fn seen(word: u64, now: u64) -> u64 {
    let more = match now.wrapping_sub(word) & NUMBER {
        0 => return word,
        more if more <= NUMBER / 2 => more,
        _ => 1,
    };
    ON | ((word >> NUMBER_BITS & MOST) + more).min(MOST) << NUMBER_BITS | now
}

fn count_updates(word: &AtomicU64) {
    if is_on(word) {
        look(|now| {
            let _ = word.fetch_update(Ordering::AcqRel, Ordering::Acquire,
                |old| (old & ON != 0).then(|| seen(old, now)));
        });
    }
}

fn waiting(word: &AtomicU64, told: &AtomicU64) -> bool {
    word.load(Ordering::Acquire) >> NUMBER_BITS & MOST != 0
        || told.load(Ordering::Acquire) < MATCHES.load(Ordering::Acquire)
}

/// Whether a read would find an interrupt. The clock is not looked at again for
/// one that already waits.
pub fn ready(word: &AtomicU64, told: &AtomicU64) -> bool {
    if !waiting(word, told) {
        count_updates(word);
        super::rtc::look_at_alarm();
    }
    waiting(word, told)
}

/// Held while one reader takes what waits. An open's updates and its matches are in two
/// words, and two readers that share it would otherwise get one kind each.
static TAKING: IrqSpinLock<()> = IrqSpinLock::new(());

/// What read(2) gives: the kinds of interrupt in the low byte, and above it how
/// many came since the last read. None when there was none.
fn take(word: &AtomicU64, told: &AtomicU64) -> Option<u64> {
    count_updates(word);
    let taking = TAKING.lock();
    let updates = word.fetch_and(ON | NUMBER, Ordering::AcqRel) >> NUMBER_BITS & MOST;
    let alarms = tell(told, MATCHES.load(Ordering::Acquire));
    drop(taking);
    if updates + alarms == 0 {
        return None;
    }
    Some((updates + alarms) << 8 | INTERRUPT
        | if updates != 0 { UPDATE } else { 0 }
        | if alarms != 0 { MATCH } else { 0 })
}

/// read(2): what `take` gives, after a `wait` for it if the caller waits. EINVAL
/// while counting and the alarm are both off, also when that happens during the wait.
pub fn read(
    word: &AtomicU64,
    told: &AtomicU64,
    nonblocking: bool,
    mut wait: impl FnMut() -> Result<(), u64>,
) -> Result<u64, u64> {
    loop {
        let alarm_on = super::rtc::look_at_alarm();
        if let Some(interrupts) = take(word, told) {
            return Ok(interrupts);
        }
        if !is_on(word) && !alarm_on {
            return Err(EINVAL);
        }
        if nonblocking {
            return Err(EAGAIN);
        }
        wait()?;
    }
}
