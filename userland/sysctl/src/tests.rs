use super::*;

#[test]
fn failed_output_does_not_drop_later_settings() {
    let root = std::env::temp_dir().join(format!("sysctl-output-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    fs::create_dir_all(root.join("proc/sys/kernel")).unwrap();
    fs::create_dir_all(root.join("etc/sysctl.d")).unwrap();
    let key = root.join("proc/sys/kernel/domainname");
    let first = root.join("etc/sysctl.d/10-first.conf");
    let last = root.join("etc/sysctl.conf");
    fs::write(&first, b"kernel.domainname=first\n").unwrap();
    fs::write(&last, b"kernel.domainname=last\n").unwrap();

    let values = [
        vec!["-p".into(), first.into_os_string(), last.into_os_string()],
        vec!["--system".into()],
        vec![
            "kernel.domainname=first".into(),
            "kernel.domainname=last".into(),
        ],
    ]
    .map(|args| {
        fs::write(&key, "old\n").unwrap();
        // A zero-length destination fails on the first byte of output.
        let err = run(&args, &root, &mut &mut [][..]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WriteZero);
        fs::read_to_string(&key).unwrap()
    });
    fs::remove_dir_all(root).unwrap();
    assert_eq!(values, ["last\n"; 3]);
}

#[test]
fn system_masks_by_basename_sorts_across_directories_and_applies_local_last() {
    let root = std::env::temp_dir().join(format!("sysctl-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    for dir in ["proc/sys/kernel", "etc/sysctl.d", "usr/lib/sysctl.d"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    let key = root.join("proc/sys/kernel/domainname");
    fs::write(&key, b"old\n").unwrap();
    for (path, value) in [
        ("usr/lib/sysctl.d/10-a.conf", "masked"),
        ("etc/sysctl.d/10-a.conf", "first"),
        ("usr/lib/sysctl.d/20-b.conf", "second"),
        ("etc/sysctl.conf", "last"),
    ] {
        fs::write(
            root.join(path),
            format!("ignored.key=skip\nkernel.domainname = {value}\n"),
        )
        .unwrap();
    }
    let mut out = Vec::new();
    let result = run(
        &["--system", "-r", "^kernel\\."].map(OsString::from),
        &root,
        &mut out,
    );
    let last = fs::read(key).unwrap();
    fs::remove_dir_all(root).unwrap();
    assert!(result.unwrap());
    assert_eq!(last, b"last\n");
    let lines: Vec<_> = out
        .split(|b| *b == b'\n')
        .filter(|s| s.starts_with(b"kernel."))
        .collect();
    assert_eq!(
        lines,
        [
            b"kernel.domainname = first".as_slice(),
            b"kernel.domainname = second",
            b"kernel.domainname = last"
        ]
    );
}
