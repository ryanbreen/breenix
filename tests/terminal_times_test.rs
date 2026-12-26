//! The access and modification times of a terminal (`kernel/src/tty/times.rs`), which
//! w(1) and who(1) read as how long its user has been idle.
#[path = "../kernel/src/tty/times.rs"]
mod times;
mod console {
    pub mod vt {
        pub const VT_COUNT: usize = 8;
    }
}
mod time {
    use std::cell::Cell;
    thread_local!(pub static NOW: Cell<i64> = const { Cell::new(1000) });
    pub fn current_unix_time_coarse() -> i64 {
        NOW.get()
    }
    pub mod rtc {
        pub fn get_boot_wall_time() -> u64 {
            900
        }
    }
}
use time::NOW;
use times::{Shown, Times};

fn shown(accessed: i64, modified: i64, changed: i64) -> Shown {
    Shown { accessed, modified, changed }
}

#[test]
fn reading_and_writing_each_move_their_own_time() {
    NOW.set(1000);
    let terminal = Times::begun();
    assert_eq!(terminal.shown(), shown(1000, 1000, 1000));
    NOW.set(1060);
    terminal.was_written();
    // POSIX write(): the time of the last status change moves too.
    assert_eq!(terminal.shown(), shown(1000, 1060, 1060));
    NOW.set(1070);
    terminal.was_read();
    assert_eq!(terminal.shown(), shown(1070, 1060, 1060));
    NOW.set(1080);
    terminal.was_changed();
    assert_eq!(terminal.shown(), shown(1070, 1060, 1080));
    // The clock was set back, and the times follow it.
    NOW.set(500);
    terminal.was_read();
    assert_eq!(terminal.shown(), shown(500, 1060, 1080));
}

#[test]
fn a_terminal_nobody_used_dates_from_the_boot() {
    NOW.set(2000);
    assert_eq!(times::since_boot(), shown(900, 900, 900));
    let third = times::vt(3).unwrap();
    assert_eq!(third.shown(), shown(900, 900, 900));
    third.was_read();
    assert_eq!(third.shown(), shown(2000, 900, 900));
    assert_eq!(times::vt(4).unwrap().shown(), shown(900, 900, 900), "each terminal has its own");
    assert!(times::vt(0).is_none() && times::vt(9).is_none());
    times::SEAT.begin();
    assert_eq!(times::SEAT.shown(), shown(2000, 2000, 2000));
}
