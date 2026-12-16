use super::*;
use std::fs;

#[test]
fn terminal_width() {
    let mut line = "a───\x1b[1mlongname\x1b[0m".as_bytes().to_vec();
    clip(&mut line, 9);
    assert_eq!(line, "a───\x1b[1mlo\x1b[0m...".as_bytes());
}

#[test]
fn snapshot() {
    let root = std::env::temp_dir().join(format!("pstree-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let proc = bu_proc::Proc::new(&root);
    for (pid, parent, name, uid, ticks) in [
        (1, 0, "init", 0, 0),
        (2, 1, "parent", 2, 200),
        (3, 2, "leaf", 2, 1000),
        (4, 2, "peer", 3, 90),
    ] {
        let dir = proc.process(pid);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("stat"),
            format!(
                "{pid} ({name}) S {parent} 1 1 0 -1 0 0 0 0 0 {ticks} 0 0 0 20 0 1 0 100 10240 2"
            ),
        )
        .unwrap();
        fs::write(
            dir.join("status"),
            format!("Uid:\t{uid} {uid} {uid} {uid}\nGid:\t1 1 1 1\n"),
        )
        .unwrap();
        fs::write(dir.join("cmdline"), b"program\0\x1b\n\xff\0").unwrap();
    }
    let run = |args: &[&str]| {
        let mut out = Vec::new();
        execute(
            &proc,
            3,
            args.iter().map(|a| a.as_bytes()).collect(),
            None,
            &mut out,
        )
        .unwrap();
        out
    };
    assert_eq!(run(&["-Asp", "3"]), b"init(1)---parent(2)---leaf(3)\n");
    assert_eq!(
        run(&["-Aau", "2"]),
        b"parent,2 \\033\\012\\377\n  |-leaf \\033\\012\\377\n  `-peer,3 \\033\\012\\377\n"
    );
    fs::create_dir(root.join("etc")).unwrap();
    fs::write(root.join("etc/passwd"), "alice:x:2:2::/:/\n").unwrap();
    assert_eq!(run(&["-A", "alice"]), b"parent-+-leaf\n       `-peer\n");
    assert_eq!(run(&["-Apu", "3"]), b"leaf(3,alice)\n");
    assert_eq!(run(&["-Aapu", "3"]), b"leaf,3,alice \\033\\012\\377\n");
    fs::remove_dir_all(root).unwrap();
}
