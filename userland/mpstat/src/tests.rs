use super::*;
#[test]
fn report_uses_sysstat_columns() {
    let mut output = Vec::new();
    let mut data = Sample::new();
    data.insert(None, [0; 10]);
    data.insert(Some(0), [0; 10]);
    Cpus {
        all: true,
        ..Default::default()
    }
    .report(&mut output, "08:01:23", "08:01:24", &Sample::new(), &data)
    .unwrap();
    let text = std::str::from_utf8(&output).unwrap();
    assert_eq!(text.lines().nth(1).unwrap(),"08:01:23     CPU    %usr   %nice    %sys %iowait    %irq   %soft  %steal  %guest  %gnice   %idle");
    assert_eq!(text.lines().nth(3).unwrap().len(), 96);
    assert!(text.lines().nth(1).unwrap().ends_with("%idle"));
    assert!(text.lines().nth(3).unwrap().ends_with("100.00"));
}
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
