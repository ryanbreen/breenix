//! The hardware clock's update interrupt, rtc(4): RTC_UIE_ON on `/dev/rtc0` makes
//! the device readable at each new second, until RTC_UIE_OFF or the last close.
//!
//! Breenix takes no interrupt from the clock. A reader that waits looks at the
//! clock each millisecond instead, and nobody looks when nobody waits. What one
//! open of the device has counted is one word of its open file description: the
//! top bit says that counting is on, the next 23 count the interrupts since the
//! last read, and the low 40 have the clock's last second.
use core::sync::atomic::{AtomicU64, Ordering};

const ON: u64 = 1 << 63;
const SECOND_BITS: u32 = 40;
const SECOND: u64 = (1 << SECOND_BITS) - 1;
const MOST: u64 = (1 << 23) - 1;
/// linux/rtc.h's RTC_IRQF and RTC_UF, the low byte of what read(2) gives.
const UPDATE: u64 = 0x90;

/// Count from the second `now`, or stop.
pub fn set(word: &AtomicU64, now: Option<u64>) {
    word.store(now.map_or(0, |now| ON | now & SECOND), Ordering::Release);
}

pub fn is_on(word: &AtomicU64) -> bool {
    word.load(Ordering::Acquire) & ON != 0
}

/// The word once the clock shows `now`. A clock that was set meanwhile
/// interrupts once.
fn seen(word: u64, now: u64) -> u64 {
    let (last, count) = (word & SECOND, word >> SECOND_BITS & MOST);
    let more = match now {
        now if now == last => return word,
        now if now > last && now - last < 3600 => now - last,
        _ => 1,
    };
    ON | (count + more).min(MOST) << SECOND_BITS | now & SECOND
}

fn look(word: &AtomicU64, clock: impl FnOnce() -> Option<u64>) {
    if is_on(word) {
        if let Some(now) = clock() {
            let _ = word.fetch_update(Ordering::AcqRel, Ordering::Acquire,
                |old| (old & ON != 0).then(|| seen(old, now)));
        }
    }
}

fn waiting(word: &AtomicU64) -> bool {
    word.load(Ordering::Acquire) >> SECOND_BITS & MOST != 0
}

/// Whether a read would find an interrupt. The clock is not looked at again for
/// one that already waits.
pub fn ready(word: &AtomicU64) -> bool {
    ready_with(word, super::rtc::glance)
}

fn ready_with(word: &AtomicU64, clock: impl FnOnce() -> Option<u64>) -> bool {
    if !waiting(word) {
        look(word, clock);
    }
    waiting(word)
}

/// What read(2) gives: the kinds of interrupt in the low byte, and above it how
/// many came since the last read. None when there was none.
pub fn take(word: &AtomicU64) -> Option<u64> {
    take_with(word, super::rtc::glance)
}

fn take_with(word: &AtomicU64, clock: impl FnOnce() -> Option<u64>) -> Option<u64> {
    look(word, clock);
    let old = word.fetch_and(ON | SECOND, Ordering::AcqRel);
    match old >> SECOND_BITS & MOST {
        0 => None,
        count => Some(count << 8 | UPDATE),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_new_second_is_one_interrupt_until_it_is_read() {
        let word = AtomicU64::new(0);
        assert!(!ready_with(&word, || panic!("a look at the clock while off")));
        set(&word, Some(1_798_200_000));
        assert!(!ready_with(&word, || Some(1_798_200_000)));
        assert!(!ready_with(&word, || None)); // An update is in progress.
        assert!(ready_with(&word, || Some(1_798_200_001)));
        assert!(ready_with(&word, || panic!("a look while one waits")));
        assert_eq!(take_with(&word, || Some(1_798_200_003)), Some(3 << 8 | 0x90));
        assert_eq!(take_with(&word, || Some(1_798_200_003)), None);
        // Set back, and set far ahead: a new second each time.
        assert_eq!(take_with(&word, || Some(5)), Some(1 << 8 | 0x90));
        assert_eq!(take_with(&word, || Some(1_798_200_000)), Some(1 << 8 | 0x90));
        set(&word, None);
        assert!(!is_on(&word));
        assert_eq!(take_with(&word, || panic!("off")), None);
    }

    #[test]
    fn the_count_stops_at_its_most() {
        let word = AtomicU64::new(ON | MOST << SECOND_BITS | 7);
        assert_eq!(take_with(&word, || Some(9)), Some(MOST << 8 | 0x90));
        assert!(is_on(&word));
    }
}
