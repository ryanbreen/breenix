use super::*;

#[path = "../../../kernel/src/fs/procfs/reports.rs"]
#[expect(
    dead_code,
    reason = "vmstat only consumes the slab report, not the lock report"
)]
mod reports;

#[test]
fn slabs_from_kernel_report() {
    let mut report = String::from(reports::HEADER);
    reports::slab(&mut report, "sample", 1024, 8, 2, 3, 1, 10).unwrap();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("slabs-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let proc = Proc::new(&root);
    fs::create_dir(proc.procfs()).unwrap();
    fs::write(proc.procfs().join("slabinfo"), report).unwrap();
    let mut out = Vec::new();
    let result = slabs(&proc, &mut out);
    fs::remove_dir_all(root).unwrap();
    result.unwrap();
    assert_eq!(
        std::str::from_utf8(&out)
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>(),
        ["Cache", "Num", "Total", "Size", "Pages", "sample", "10", "24", "1024", "2"]
    );
}

#[test]
fn rates_and_missing_active() {
    let read = |dir: &str| {
        Sample::read(&Proc::new(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(dir),
        ))
        .unwrap()
    };
    let a = read("before");
    let b = read("after");
    assert_eq!(
        b.values(Some(&a), 2., true, b'K').join(" "),
        "1 1 64 512 - - 4 8 6 10 11 17 20 30 40 10 0 0"
    );
    assert_eq!(
        a.values(None, 10., false, b'K').join(" "),
        "0 0 64 512 32 72 0 0 2 3 10 20 10 20 70 0 0 0"
    );
}
