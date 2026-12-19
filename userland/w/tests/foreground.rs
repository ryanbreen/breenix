use std::fs;
#[test]
fn foreground_is_not_the_whole_terminal() {
    let root = std::env::temp_dir().join(format!("w-fixture-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let proc = bu_proc::Proc::new(&root);
    for (pid, group, tty, cpu) in [(40, 40, 1026, 100), (41, 41, 1026, 10), (42, 42, 1027, 200)] {
        let dir = proc.process(pid);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("stat"),
            format!("{pid} (job) S 1 {group} 40 {tty} 41 0 0 0 0 0 {cpu} 2 0 0 0 0 1 0 12"),
        )
        .unwrap();
        fs::write(dir.join("cmdline"), b"job\0\xff\0").unwrap();
    }
    let mut rows = proc.select(|_| true).unwrap();
    let result = w::activity(&proc, &rows, b"tty2").unwrap();
    assert_eq!(result, (114, 12, b"job \xff".to_vec()));
    for s in &mut rows {
        let path = proc.process(s.pid).join("stat");
        fs::write(
            &path,
            fs::read_to_string(&path)
                .unwrap()
                .replace(" 41 0 0", " -1 0 0"),
        )
        .unwrap();
        *s = proc.stat(s.pid).unwrap();
    }
    assert!(w::activity(&proc, &rows, b"tty2").is_none());
    fs::remove_dir_all(root).unwrap();
}
