use super::*;
#[test]
fn interrupts_follow_cpu_labels() {
    let records = interrupts(b" CPU0 CPU2\n 32: 7 12 GIC timer\n").unwrap();
    assert_eq!(records[&2][b"32".as_slice()], 12);
    assert_eq!(records[&0][b"32".as_slice()], 7);
}
#[test]
fn interval_excludes_double_counted_guest() {
    let before = [10; 10];
    let now = [40, 20, 20, 60, 10, 10, 10, 10, 15, 12];
    assert_eq!(
        percent(now, before),
        [25., 8., 10., 0., 0., 0., 0., 5., 2., 50.]
    );
    assert_eq!(percent(now, now)[9], 100.);
}
