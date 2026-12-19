#[path = "../kernel/src/fs/devfs/watchdog_state.rs"]
mod watchdog_state;
use watchdog_state::Timer;

#[test]
fn only_magic_last_write_disarms() {
    let mut timer = Timer::new();
    assert!(timer.open(0));
    assert!(!timer.open(1));
    assert!(!timer.set(0, 2));
    assert!(timer.set(3, 10));
    assert_eq!(timer.timeout(), 3);
    timer.keepalive(3000);
    assert!(!timer.expired(3011));
    timer.write(b"V", 4000);
    timer.write(b".", 4001);
    timer.close();
    assert!(!timer.expired(7000));
    assert!(timer.expired(7001));
    let mut timer = Timer::new();
    assert!(timer.open(0));
    timer.write(b"aV", 1);
    timer.close();
    assert!(!timer.expired(u64::MAX));
    assert!(timer.open(100));
}
