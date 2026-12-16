#[path = "../kernel/src/time/discipline.rs"]
mod discipline;
#[path = "../libs/libbreenix/src/clock_slew.rs"]
mod slew;
use discipline::*;

#[test]
fn rate_changes_preserve_elapsed_correction_and_pending_slew() {
    let mut clock = Discipline::new(5000);
    let mut tx = [0; 26];
    tx[0] = 0x8001;
    tx[1] = -2000;
    clock.adjust(&mut tx, true, 0).unwrap();
    tx[0] = 2;
    tx[2] = i64::MAX;
    clock.adjust(&mut tx, true, 1_000_000_000).unwrap();
    assert_eq!((tx[1], tx[2], tx[11]), (-1500, 32768000, 5000));
    assert_eq!(clock.base_ns, -500000);
    assert_eq!(clock.correction(2_000_000_000), 0);
    tx[0] = 0x4002;
    tx[2] = i64::MIN;
    tx[11] = 5500;
    clock.adjust(&mut tx, true, 2_000_000_000).unwrap();
    assert_eq!(tx[2], -32768000);
    assert_eq!(clock.correction(3_000_000_000), 99_000_000);
    tx[0] = 0xa001;
    tx[5] = -1;
    clock.adjust(&mut tx, false, 3_000_000_000).unwrap();
    assert_eq!((tx[1], tx[2], tx[5], tx[11]), (-500, -32768000, 0, 5500));
    assert_eq!(clock.start, 2_000_000_000);
}

#[test]
fn tick_limits_and_unauthorized_writes_are_atomic() {
    let mut clock = Discipline::new(1000);
    for mode in [2, 0x4000, 0x4002, 0x8001] {
        let mut tx = [0; 26];
        tx[0] = mode;
        tx[11] = 1100;
        assert_eq!(clock.adjust(&mut tx, false, 10), Err(1));
    }
    for tick in [899, 1101] {
        let mut tx = [0; 26];
        tx[0] = 0x4002;
        tx[2] = 123;
        tx[11] = tick;
        assert_eq!(clock.adjust(&mut tx, true, 10), Err(22));
    }
    let mut tx = [99; 26];
    tx[0] = 0;
    clock.adjust(&mut tx, false, 10).unwrap();
    assert_eq!((tx[1], tx[2], tx[5], tx[11]), (0, 0, 0, 1000));
    tx[0] = 0x4000;
    tx[11] = 900;
    clock.adjust(&mut tx, true, 10).unwrap();
    assert_eq!(clock.correction(1_000_000_010), -100_000_000);
}
