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

// The widths are those a Linux system printed for its own disks.
#[test]
fn partitions_count_1024_byte_blocks() {
    let mut out = String::from(reports::PARTITIONS_HEADER);
    reports::partition(&mut out, 8, 0, 64 << 20, "disk0").unwrap();
    reports::partition(&mut out, 259, 1, 1536, "disk0p1").unwrap();
    assert_eq!(out, "major minor  #blocks  name\n\n   8        0      65536 disk0\n 259        1          1 disk0p1\n");
}

#[test]
fn diskstats_has_the_iostats_fields_after_the_name() {
    let mut out = String::new();
    let fields: Vec<u64> = (1..=17).collect();
    reports::disk(&mut out, 259, 257, "disk1p1", &fields).unwrap();
    assert_eq!(out, " 259     257 disk1p1 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17\n");
}
