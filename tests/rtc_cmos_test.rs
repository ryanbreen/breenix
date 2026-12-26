// Host-side behavioral tests for the CMOS sampling and cache decisions.
#[path = "../kernel/src/time/cmos.rs"]
mod cmos;
#[path = "../kernel/src/time/rtc_tick.rs"]
mod rtc_tick;
mod sync {
    pub struct IrqSpinLock<T>(std::sync::Mutex<T>);
    impl<T> IrqSpinLock<T> {
        pub const fn new(value: T) -> Self { Self(std::sync::Mutex::new(value)) }
        pub fn lock(&self) -> std::sync::MutexGuard<'_, T> { self.0.lock().unwrap() }
    }
}
/// The clock as this thread sees it, and what happens while it is looked at.
mod rtc {
    use std::cell::{Cell, RefCell};
    thread_local!(pub static CLOCK: Cell<Option<u64>> = const { Cell::new(None) });
    thread_local!(pub static LOOKING: RefCell<Box<dyn FnMut()>> = RefCell::new(Box::new(|| ())));
    pub fn glance() -> Option<u64> {
        let now = CLOCK.get();
        LOOKING.with_borrow_mut(|looking| looking());
        now
    }
    thread_local!(pub static ALARM_ON: Cell<bool> = const { Cell::new(false) });
    // The alarm matches at the next look.
    thread_local!(pub static MATCHES: Cell<bool> = const { Cell::new(false) });
    pub fn look_at_alarm() -> bool {
        if ALARM_ON.get() && MATCHES.replace(false) {
            super::rtc_tick::alarm_matched();
        }
        ALARM_ON.get()
    }
}
use std::sync::{atomic::{AtomicU64, Ordering}, mpsc, Arc, Mutex};
use std::time::Duration;

const START: u64 = 1_798_200_000;
/// What setting the clock added is one number for all, so these tests take turns.
static CLOCK: Mutex<()> = Mutex::new(());

/// A read that does not wait, with the clock at `now`: the count, or the error.
fn count(word: &AtomicU64, now: u64) -> Result<u64, u64> {
    rtc::CLOCK.set(Some(now));
    rtc_tick::read(word, true, || panic!("a wait")).map(|got| {
        assert_eq!(got & 0xff, 0x90);
        got >> 8
    })
}

fn counting(from: u64) -> AtomicU64 {
    let word = AtomicU64::new(0);
    rtc_tick::open(&word);
    rtc::CLOCK.set(Some(from));
    rtc_tick::start(&word).unwrap();
    word
}

#[test]
fn each_update_is_one_interrupt_until_it_is_read() {
    let _turn = CLOCK.lock();
    let word = AtomicU64::new(0);
    rtc_tick::open(&word);
    rtc::CLOCK.set(None); // An update is in progress.
    assert_eq!(rtc_tick::start(&word), None);
    assert!(!rtc_tick::ready(&word));
    assert_eq!(count(&word, START), Err(22));
    let word = counting(START);
    assert!(!rtc_tick::ready(&word));
    assert_eq!(count(&word, START), Err(11));
    rtc::CLOCK.set(None);
    assert!(!rtc_tick::ready(&word));
    rtc::CLOCK.set(Some(START + 1));
    assert!(rtc_tick::ready(&word));
    assert_eq!(count(&word, START + 3), Ok(3));
    assert_eq!(count(&word, START + 3), Err(11));
    // rtc(4) counts each interrupt since the last read, after hours too.
    assert_eq!(count(&word, START + 3 + 7200), Ok(7200));
    // A virtual machine's host set the clock back.
    assert_eq!(count(&word, START), Ok(1));
    assert_eq!(count(&word, START + 1), Ok(1));
    assert_eq!(count(&word, START + (1 << 24)), Ok((1 << 23) - 1));
}

#[test]
fn setting_the_clock_is_no_update() {
    let _turn = CLOCK.lock();
    let word = counting(START);
    let set = |from: u64, to: u64| {
        rtc::CLOCK.set(Some(from));
        rtc_tick::set_clock(to, || rtc::CLOCK.set(Some(to))).unwrap();
    };
    set(START + 2, START + 50_000);
    assert_eq!(count(&word, START + 50_001), Ok(3));
    set(START + 50_001, 946_684_800);
    assert_eq!(count(&word, 946_684_800), Err(11));
    assert_eq!(count(&word, 946_684_802), Ok(2));
    rtc::CLOCK.set(None);
    assert_eq!(rtc_tick::set_clock(5, || panic!("a write during an update")), None);
}

#[test]
fn turning_the_interrupt_off_ends_a_wait() {
    let _turn = CLOCK.lock();
    let word = counting(START);
    let mut waits = 0;
    let read = rtc_tick::read(&word, false, || {
        waits += 1;
        assert!(waits < 3, "the reader goes on waiting");
        if waits == 2 {
            rtc_tick::stop(&word);
        }
        Ok(())
    });
    assert_eq!((read, waits), (Err(22), 2));
    let word = counting(START);
    assert_eq!(rtc_tick::read(&word, false, || Err(4)), Err(4));
}

/// rtc(4): the low byte has the kinds of interrupt, RTC_IRQF with RTC_AF, RTC_UF, or
/// both, and the bytes above it how many there were.
#[test]
fn an_alarm_is_read_once_by_each_open_that_was_there() {
    let _turn = CLOCK.lock();
    let (first, second) = (AtomicU64::new(0), AtomicU64::new(0));
    rtc_tick::open(&first);
    rtc_tick::open(&second);
    let read = |word: &AtomicU64| rtc_tick::read(word, true, || panic!("a wait"));
    assert_eq!(read(&first), Err(22), "both interrupts are off");
    rtc::ALARM_ON.set(true);
    assert_eq!(read(&first), Err(11));
    assert!(!rtc_tick::ready(&first));
    rtc::MATCHES.set(true);
    assert!(rtc_tick::ready(&first) && rtc_tick::ready(&second));
    let late = AtomicU64::new(0);
    rtc_tick::open(&late);
    assert!(!rtc_tick::ready(&late), "an open is not told of an earlier match");
    assert_eq!(read(&first), Ok(0x1a0));
    assert_eq!(read(&first), Err(11));
    // A match stays readable once the alarm is off, and RTC_UIE_ON and OFF keep it.
    rtc::ALARM_ON.set(false);
    rtc::CLOCK.set(Some(START));
    rtc_tick::start(&second).unwrap();
    rtc_tick::stop(&second);
    assert_eq!(read(&second), Ok(0x1a0));
    assert_eq!(read(&second), Err(22));
    // Both kinds between two reads.
    rtc_tick::start(&first).unwrap();
    rtc::ALARM_ON.set(true);
    rtc::MATCHES.set(true);
    rtc::CLOCK.set(Some(START + 2));
    assert_eq!(read(&first), Ok(0x3b0));
    // The word's number of the last match goes past its end.
    for _ in 0..300 {
        rtc::MATCHES.set(true);
        assert_eq!(read(&first), Ok(0x1a0));
    }
    rtc::ALARM_ON.set(false);
}

#[test]
fn a_read_waits_for_the_alarm_until_it_is_turned_off() {
    let _turn = CLOCK.lock();
    let word = AtomicU64::new(0);
    rtc_tick::open(&word);
    rtc::ALARM_ON.set(true);
    let mut waits = 0;
    let read = rtc_tick::read(&word, false, || {
        waits += 1;
        rtc::MATCHES.set(waits == 3);
        Ok(())
    });
    assert_eq!((read, waits), (Ok(0x1a0), 3));
    let read = rtc_tick::read(&word, false, || {
        rtc::ALARM_ON.set(false);
        Ok(())
    });
    assert_eq!(read, Err(22));
}

/// One reader has looked at the clock and is held up. Another one looks a second
/// later meanwhile, and what the first one saw must not count as a clock set back.
#[test]
fn looks_are_counted_in_the_order_in_which_they_were_made() {
    let _turn = CLOCK.lock();
    let word = Arc::new(counting(START));
    let (looked, has_looked) = mpsc::channel();
    let (done, is_done) = mpsc::channel();
    let first = std::thread::spawn({
        let word = word.clone();
        move || {
            rtc::CLOCK.set(Some(START + 1));
            rtc::LOOKING.set(Box::new(move || {
                looked.send(()).unwrap();
                // The other look can only end first if nothing keeps it waiting.
                let _ = is_done.recv_timeout(Duration::from_millis(200));
            }));
            rtc_tick::ready(&word)
        }
    });
    has_looked.recv().unwrap();
    rtc::CLOCK.set(Some(START + 2));
    rtc_tick::ready(&word);
    let _ = done.send(());
    assert!(first.join().unwrap());
    assert!(word.load(Ordering::Acquire) != 0);
    assert_eq!(count(&word, START + 2), Ok(2));
}

/// MC146818A: with SET the calendar stands still, with the divider in reset the
/// second starts over, and the first update comes half a second after it runs.
#[test]
fn setting_the_calendar_starts_its_second_and_keeps_the_formats() {
    for (status, time, bytes) in [
        (0x02, [59, 8, 23, 31, 12, 26], [0x59, 0x08, 0x23, 0x31, 0x12, 0x26]),
        (0x06, [59, 8, 23, 31, 12, 26], [59, 8, 23, 31, 12, 26]),
        (0x00, [1, 2, 12, 3, 4, 27], [0x01, 0x02, 0x92, 0x03, 0x04, 0x27]),
        (0x20, [1, 2, 0, 3, 4, 27], [0x01, 0x02, 0x12, 0x03, 0x04, 0x27]),
        (0x83, [1, 2, 13, 3, 4, 27], [0x01, 0x02, 0x13, 0x03, 0x04, 0x27]),
    ] {
        let mut writes = Vec::new();
        cmos::set(time, |register, value| match (register, value) {
            (_, Some(value)) => { writes.push((register, value)); value }
            (0x0a, None) => 0x80 | 0x26, // An update in progress, and a rate of 6.
            (0x0b, None) => status,
            _ => panic!("read of {register:#x}"),
        });
        let mut expected = vec![(0x0b, status | 0x80), (0x0a, 0x76)];
        expected.extend([0x00, 0x02, 0x04, 0x07, 0x08, 0x09].into_iter().zip(bytes));
        expected.extend([(0x0a, 0x26), (0x0b, status & !0x81)]);
        assert_eq!(writes, expected, "status {status:#x}");
    }
}
