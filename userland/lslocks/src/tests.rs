use super::*;
#[test]
fn waiting_range_and_owner_filter() {
    let table=b"2: POSIX ADVISORY WRITE 70 08:1a:555 19 EOF\n2: -> POSIX ADVISORY READ 80 08:1a:555 32 60\n";
    let mut out = Vec::new();
    report(
        table,
        &Proc::new("/absent"),
        &Options {
            pid: Some(80),
            raw: true,
            ..Default::default()
        },
        &["PID", "MODE", "START", "END", "BLOCKER", "MAJ:MIN", "INODE"],
        &mut out,
    )
    .unwrap();
    assert_eq!(
        out,
        b"PID MODE START END BLOCKER MAJ:MIN INODE\n80 READ* 32 60 70 8:26 555\n"
    );
}
#[test]
fn inaccessible_path_uses_matching_mount() {
    let lock = Lock::parse(b"1: FLOCK ADVISORY WRITE 9 00:02:77 0 EOF").unwrap();
    assert_eq!(
        mount_path(&lock, b"dev /wrong ext2 rw 0 0\n", |_| Some(1)),
        None
    );
    assert_eq!(
        mount_path(&lock, b"dev /d\\040\xff ext2 rw 0 0\n", |_| Some(2)),
        Some(b"/d \xff...".to_vec())
    );
}
