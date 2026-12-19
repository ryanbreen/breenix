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

#[test]
fn command_bytes_cannot_split_rows() {
    let root = std::env::temp_dir().join(format!("lslocks-{}", std::process::id()));
    let dir = root.join("proc/70");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("comm"), b"a\n\x1b\x07\xff \\\xc3\xa9\n").unwrap();
    let mut results = Vec::new();
    for raw in [false, true] {
        let mut out = Vec::new();
        report(
            b"2: POSIX ADVISORY WRITE 70 08:1a:555 19 EOF\n",
            &Proc::new(&root),
            &Options {
                raw,
                noheadings: true,
                ..Default::default()
            },
            &["COMMAND"],
            &mut out,
        )
        .unwrap();
        results.push(out);
    }
    fs::remove_dir_all(root).unwrap();
    assert_eq!(results[0], b"a\\x0a\\x1b\\x07\\xff \\\xc3\xa9\n");
    assert_eq!(results[1], b"a\\x0a\\x1b\\x07\\xff\\x20\\x5c\xc3\xa9\n");
}
