use super::*;
use bu_proc::Proc;
#[test]
fn memory_columns() {
    let p = Proc::new(concat!(env!("CARGO_MANIFEST_DIR"), "/fixture"));
    let m = p.meminfo().unwrap();
    let wide = report(
        &m,
        &Options {
            wide: true,
            total: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        wide.lines()
            .nth(1)
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>(),
        ["Mem:", "8192", "3072", "4096", "37", "20", "108", "5120"]
    );
    assert_eq!(
        wide.lines()
            .last()
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>(),
        ["Total:", "9216", "3328", "4864"]
    );
    let narrow = report(&m, &Options::default()).unwrap();
    assert!(narrow.contains("         128        5120"));
}
