//! The rules of timerfd_create(2), signalfd(2), and inotify(7): what a timer
//! counts, and the records that each read gives, which x86-64 and ARM64 lay out
//! alike.
use crate::errno::{EAGAIN, ECANCELED, EINVAL};
use crate::notify_rules::{self as notify, Event, Queue};
use crate::signalfd_rules as signals;
use crate::timerfd_rules::{Clock, Now, Timer, Wake, TFD_TIMER_ABSTIME, TFD_TIMER_CANCEL_ON_SET};

const SECOND: u64 = 1_000_000_000;

fn at(monotonic: u64) -> Now {
    Now { monotonic, wall: 1000 * SECOND + monotonic, wall_sets: 0 }
}

#[test]
fn a_timer_counts_from_the_clock_and_a_read_takes_the_count() {
    let mut timer = Timer::new(Clock::Monotonic);
    assert_eq!((timer.wake(&at(5)), timer.take(&at(5))), (Wake::Never, Err(EAGAIN)));
    // First after 2 s, then each 3 s.
    assert_eq!(timer.set(0, &[3, 0, 2, 0], &at(SECOND)), Ok([0; 4]));
    assert_eq!(timer.wake(&at(SECOND)), Wake::Monotonic(3 * SECOND));
    // A wait that a due timer does not end, for its next edge or for what it never
    // has, is not to look again and again.
    assert_eq!(timer.wake(&at(4 * SECOND)), Wake::Never);
    assert_eq!(timer.get(&at(SECOND + 500_000_000)), [3, 0, 1, 500_000_000]);
    let unread = timer.changes(&at(3 * SECOND));
    // The third expiration is no news to one who has not read the first.
    assert_eq!(timer.changes(&at(9 * SECOND)), unread);
    assert_eq!(timer.get(&at(10 * SECOND)), [3, 0, 2, 0]);
    assert_eq!((timer.take(&at(10 * SECOND)), timer.take(&at(10 * SECOND))), (Ok(3), Err(EAGAIN)));
    assert_eq!(timer.wake(&at(10 * SECOND)), Wake::Monotonic(12 * SECOND));
    assert_ne!(timer.changes(&at(12 * SECOND)), unread);
    // A zero value disarms it, whatever the interval.
    assert_eq!(timer.set(0, &[3, 0, 0, 0], &at(11 * SECOND)), Ok([3, 0, 1, 0]));
    assert_eq!(timer.wake(&at(11 * SECOND)), Wake::Never);
    for wrong in [[0, SECOND as i64, 1, 0], [0, 0, -1, 0], [0, 0, 1, -1]] {
        assert_eq!(timer.set(0, &wrong, &at(0)), Err(EINVAL));
    }
    assert_eq!(timer.set(4, &[0; 4], &at(0)), Err(EINVAL));
}

/// The half that no container can show: the wall clock is set.
#[test]
fn a_set_of_the_wall_clock_cancels_once_and_moves_an_absolute_time() {
    let mut timer = Timer::new(Clock::Realtime);
    let flags = TFD_TIMER_ABSTIME | TFD_TIMER_CANCEL_ON_SET;
    timer.set(flags, &[0, 0, 2000, 0], &at(0)).unwrap();
    assert!(!timer.is_ready(&at(SECOND)));
    let set = Now { monotonic: SECOND, wall: 1500 * SECOND, wall_sets: 1 };
    assert!(timer.is_ready(&set) && !timer.is_due(&set));
    assert_eq!((timer.take(&set), timer.take(&set)), (Err(ECANCELED), Err(EAGAIN)));
    let past = Now { monotonic: SECOND, wall: 2000 * SECOND, wall_sets: 1 };
    assert_eq!(timer.take(&past), Ok(1));
    // A relative one of the same clock is not moved.
    timer.set(0, &[0, 0, 5, 0], &at(0)).unwrap();
    assert_eq!(timer.wake(&at(0)), Wake::Monotonic(5 * SECOND));
    assert!(!timer.is_ready(&past));
}

#[test]
fn a_signal_record_has_the_fields_of_its_kind() {
    let field = |record: &[u8; signals::RECORD], at: usize| i32::from_ne_bytes(record[at..at + 4].try_into().unwrap());
    let word = |low: i32, high: i32| u64::from(low as u32) | u64::from(high as u32) << 32;
    // siginfo_t: signo, errno, code, and from byte 16 the fields of its kind.
    let mut info = [0u64; 16];
    info[0] = word(17, 0);
    info[1] = word(1, 0);
    info[2] = word(300, 7);
    info[3] = word(42, 0);
    info[4] = 5;
    info[5] = 6;
    let child = signals::record(17, &info);
    // ssi_signo, ssi_code, ssi_pid, ssi_uid, ssi_status, ssi_utime, and ssi_stime.
    assert_eq!([0, 8, 12, 16, 40, 56, 64].map(|at| field(&child, at)), [17, 1, 300, 7, 42, 5, 6]);
    info[1] = word(-1, 0);
    let queued = signals::record(40, &info);
    // ssi_int and ssi_ptr.
    assert_eq!([0, 8, 12, 16, 44, 48].map(|at| field(&queued, at)), [40, -1, 300, 7, 42, 42]);
    assert_eq!(signals::mask(u64::MAX), !(1 << 8 | 1 << 18));
    assert_eq!((signals::check(0o2004000, 8), signals::check(0, 16), signals::check(1, 8)), (Ok(()), Err(EINVAL), Err(EINVAL)));
}

#[test]
fn an_event_record_pads_its_name_to_the_next_record() {
    let event = |name: usize| Event { wd: 1, mask: notify::IN_CREATE, cookie: 9, name: vec![b'a'; name] };
    assert_eq!([0, 1, 15, 16, 255].map(|name| event(name).size()), [16, 32, 32, 48, 272]);
    let words: Vec<u32> = event(16).header().chunks(4).map(|word| u32::from_ne_bytes(word.try_into().unwrap())).collect();
    assert_eq!(words, [1, 0x100, 9, 32]);
}

#[test]
fn a_queue_folds_equal_neighbors_and_says_once_that_it_was_full() {
    let event = |mask| Event::plain(1, mask);
    let mut queue = Queue::new(2);
    assert_eq!([1, 1, 2, 4, 8].map(|mask| queue.push(event(mask))), [true, false, true, true, false]);
    assert_eq!((queue.bytes(), queue.taken()), (48, 3));
    assert_eq!(queue.pop(15), Err(EINVAL));
    let read: Vec<_> = std::iter::from_fn(|| queue.pop(4096).unwrap()).map(|event| (event.wd, event.mask)).collect();
    assert_eq!(read, [(1, 1), (1, 2), (-1, notify::IN_Q_OVERFLOW)]);
    // There is room again, and a new flood says so again.
    assert_eq!([1, 2, 4, 8].map(|mask| queue.push(event(mask))), [true, true, true, false]);
}

#[test]
fn a_mask_needs_an_event_and_one_way_to_treat_a_watch() {
    let wrong = [0, 1 << 27, notify::IN_MASK_ADD | notify::IN_MASK_CREATE | 1];
    assert_eq!(wrong.map(notify::check), [Err(EINVAL); 3]);
    assert_eq!(notify::check(notify::EVENTS | notify::IN_ONESHOT), Ok(()));
}
