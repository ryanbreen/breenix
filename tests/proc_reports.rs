#[path = "../kernel/src/fs/procfs/reports.rs"]
mod reports;

#[test]
fn locks_have_inclusive_ranges_and_file_identity() {
    let mut out = String::new();
    reports::lock(&mut out, 1, "POSIX", false, 44, 0x801, 99, 7, 7).unwrap();
    reports::lock(&mut out, 2, "FLOCK", true, 45, 2, 55, 0, i64::MAX).unwrap();
    assert_eq!(out, "1: POSIX ADVISORY READ 44 08:01:99 7 7\n2: FLOCK ADVISORY WRITE 45 00:02:55 0 EOF\n");
}

#[test]
fn slabinfo_counts_capacity_and_empty_slabs() {
    let mut out = String::new();
    reports::slab(&mut out, "sample", 48, 85, 1, 3, 1, 100).unwrap();
    assert_eq!(out, "sample 100 255 48 85 1 : tunables 0 0 0 : slabdata 2 3 0\n");
    assert!(reports::HEADER.starts_with("slabinfo - version: 2.1\n# name "));
}
