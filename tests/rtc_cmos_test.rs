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

/// The two words of one open.
struct Open {
    word: AtomicU64,
    told: AtomicU64,
}

impl Open {
    fn new() -> Self {
        let open = Self { word: AtomicU64::new(0), told: AtomicU64::new(0) };
        rtc_tick::open(&open.told);
        open
    }

    fn counting(from: u64) -> Self {
        let open = Self::new();
        rtc::CLOCK.set(Some(from));
        open.start().unwrap();
        open
    }

    fn start(&self) -> Option<()> {
        rtc_tick::start(&self.word)
    }

    fn stop(&self) {
        rtc_tick::stop(&self.word);
    }

    fn ready(&self) -> bool {
        rtc_tick::ready(&self.word, &self.told)
    }

    fn wait(&self, wait: impl FnMut() -> Result<(), u64>) -> Result<u64, u64> {
        rtc_tick::read(&self.word, &self.told, false, wait)
    }

    fn read(&self) -> Result<u64, u64> {
        rtc_tick::read(&self.word, &self.told, true, || panic!("a wait"))
    }

    /// A read with the clock at `now`: the count, or the error.
    fn count(&self, now: u64) -> Result<u64, u64> {
        rtc::CLOCK.set(Some(now));
        self.read().map(|got| {
            assert_eq!(got & 0xff, 0x90);
            got >> 8
        })
    }
}

#[test]
fn each_update_is_one_interrupt_until_it_is_read() {
    let _turn = CLOCK.lock();
    let word = Open::new();
    rtc::CLOCK.set(None); // An update is in progress.
    assert_eq!(word.start(), None);
    assert!(!word.ready());
    assert_eq!(word.count(START), Err(22));
    let word = Open::counting(START);
    assert!(!word.ready());
    assert_eq!(word.count(START), Err(11));
    rtc::CLOCK.set(None);
    assert!(!word.ready());
    rtc::CLOCK.set(Some(START + 1));
    assert!(word.ready());
    assert_eq!(word.count(START + 3), Ok(3));
    assert_eq!(word.count(START + 3), Err(11));
    // rtc(4) counts each interrupt since the last read, after hours too.
    assert_eq!(word.count(START + 3 + 7200), Ok(7200));
    // A virtual machine's host set the clock back.
    assert_eq!(word.count(START), Ok(1));
    assert_eq!(word.count(START + 1), Ok(1));
    assert_eq!(word.count(START + (1 << 24)), Ok((1 << 23) - 1));
}

#[test]
fn setting_the_clock_is_no_update() {
    let _turn = CLOCK.lock();
    let word = Open::counting(START);
    let set = |from: u64, to: u64| {
        rtc::CLOCK.set(Some(from));
        rtc_tick::set_clock(to, || rtc::CLOCK.set(Some(to))).unwrap();
    };
    set(START + 2, START + 50_000);
    assert_eq!(word.count(START + 50_001), Ok(3));
    set(START + 50_001, 946_684_800);
    assert_eq!(word.count(946_684_800), Err(11));
    assert_eq!(word.count(946_684_802), Ok(2));
    rtc::CLOCK.set(None);
    assert_eq!(rtc_tick::set_clock(5, || panic!("a write during an update")), None);
}

#[test]
fn turning_the_interrupt_off_ends_a_wait() {
    let _turn = CLOCK.lock();
    let word = Open::counting(START);
    let mut waits = 0;
    let read = word.wait(|| {
        waits += 1;
        assert!(waits < 3, "the reader goes on waiting");
        if waits == 2 {
            word.stop();
        }
        Ok(())
    });
    assert_eq!((read, waits), (Err(22), 2));
    let word = Open::counting(START);
    assert_eq!(word.wait(|| Err(4)), Err(4));
}

/// rtc(4): the low byte has the kinds of interrupt, RTC_IRQF with RTC_AF, RTC_UF, or
/// both, and the bytes above it how many there were.
#[test]
fn an_alarm_is_read_once_by_each_open_that_was_there() {
    let _turn = CLOCK.lock();
    let (first, second) = (Open::new(), Open::new());
    assert_eq!(first.read(), Err(22), "both interrupts are off");
    rtc::ALARM_ON.set(true);
    assert_eq!(first.read(), Err(11));
    assert!(!first.ready());
    rtc::MATCHES.set(true);
    assert!(first.ready() && second.ready());
    let late = Open::new();
    assert!(!late.ready(), "an open is not told of an earlier match");
    assert_eq!(first.read(), Ok(0x1a0));
    assert_eq!(first.read(), Err(11));
    // A match stays readable once the alarm is off, and RTC_UIE_ON and OFF keep it.
    rtc::ALARM_ON.set(false);
    rtc::CLOCK.set(Some(START));
    second.start().unwrap();
    second.stop();
    assert_eq!(second.read(), Ok(0x1a0));
    assert_eq!(second.read(), Err(22));
    // Both kinds between two reads.
    first.start().unwrap();
    rtc::ALARM_ON.set(true);
    rtc::MATCHES.set(true);
    rtc::CLOCK.set(Some(START + 2));
    assert_eq!(first.read(), Ok(0x3b0));
    // Matches wait for a reader, however many there are.
    for _ in 0..300 {
        rtc::MATCHES.set(true);
        assert_eq!(first.read(), Ok(0x1a0));
    }
    assert!(second.ready());
    assert_eq!(second.read(), Ok(301 << 8 | 0xa0));
    rtc::ALARM_ON.set(false);
}

/// Two readers share an open. One counts six matches and is held up, and the other is
/// told of seven. The first is then told of none, and the seventh is not told twice.
#[test]
fn a_reader_that_was_held_up_tells_of_no_match_again() {
    let told = AtomicU64::new(5);
    assert_eq!(rtc_tick::tell(&told, 7), 2);
    assert_eq!(rtc_tick::tell(&told, 6), 0);
    assert_eq!(rtc_tick::tell(&told, 7), 0);
    assert_eq!(rtc_tick::tell(&told, 8), 1);
}

/// Two readers share an open that an update and an alarm wait for. One read gives both,
/// and the other finds nothing. The two race over many such opens, in step.
#[test]
fn an_update_and_an_alarm_that_wait_are_one_record() {
    const OPENS: usize = 200_000;
    let _turn = CLOCK.lock();
    let opens: Vec<Open> = (0..OPENS).map(|_| Open::counting(START)).collect();
    rtc::ALARM_ON.set(true);
    rtc::MATCHES.set(true);
    rtc::CLOCK.set(Some(START + 1));
    assert!(opens.iter().all(Open::ready));
    rtc::ALARM_ON.set(false);
    let begun = [const { AtomicU64::new(0) }; 2];
    let race = |me: usize| {
        rtc::ALARM_ON.set(true);
        rtc::CLOCK.set(Some(START + 1));
        opens.iter().enumerate().map(|(at, open)| {
            if at % 16 == 0 {
                begun[me].fetch_add(1, Ordering::AcqRel);
                while begun[1 - me].load(Ordering::Acquire) < begun[me].load(Ordering::Relaxed) {
                    std::hint::spin_loop();
                }
            }
            open.read()
        }).collect::<Vec<_>>()
    };
    let (first, second) = std::thread::scope(|scope| {
        let other = scope.spawn(|| race(1));
        (race(0), other.join().unwrap())
    });
    rtc::ALARM_ON.set(false);
    let whole = [(Ok(0x2b0), Err(11)), (Err(11), Ok(0x2b0))];
    let split = first.into_iter().zip(second).filter(|both| !whole.contains(both)).count();
    assert_eq!(split, 0, "of {OPENS} opens gave each reader a part");
}

#[test]
fn a_read_waits_for_the_alarm_until_it_is_turned_off() {
    let _turn = CLOCK.lock();
    let word = Open::new();
    rtc::ALARM_ON.set(true);
    let mut waits = 0;
    let read = word.wait(|| {
        waits += 1;
        rtc::MATCHES.set(waits == 3);
        Ok(())
    });
    assert_eq!((read, waits), (Ok(0x1a0), 3));
    let read = word.wait(|| {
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
    let word = Arc::new(Open::counting(START));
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
            word.ready()
        }
    });
    has_looked.recv().unwrap();
    rtc::CLOCK.set(Some(START + 2));
    word.ready();
    let _ = done.send(());
    assert!(first.join().unwrap());
    assert!(word.word.load(Ordering::Acquire) != 0);
    assert_eq!(word.count(START + 2), Ok(2));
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
