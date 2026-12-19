use std::{
    io::Write,
    process::{Command, Stdio},
};

fn logger() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_logger"));
    c.args([
        "--no-act",
        "--socket-errors=off",
        "-s",
        "-t",
        "job",
        "--rfc5424=notime,nohost,notq",
    ]);
    c
}

#[test]
fn bounded_records() {
    let mut child = logger()
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || {
        input.write_all(&vec![b'x'; 400000]).unwrap();
        input.write_all(b"\nafter\n").unwrap();
    });
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap();
    assert!(out.status.success());
    let mut rows = out.stderr.split(|&b| b == b'\n');
    let header = b"<13>1 - - job - - - ";
    for body in vec![b'x'; 400000].chunks(1024) {
        assert_eq!(
            rows.next().unwrap().strip_prefix(header).unwrap().len(),
            body.len()
        );
    }
    assert_eq!(
        rows.next().unwrap().strip_prefix(header),
        Some(b"after".as_slice())
    );
    let out = logger().arg("y".repeat(3000)).output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        out.stderr,
        [header.as_slice(), &[b'y'; 1024], b"\n"].concat()
    );
}

#[test]
fn pid_field_matches_child() {
    let child = logger()
        .args(["-i", "ok"])
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        out.stderr,
        format!("<13>1 - - job {pid} - - ok\n").as_bytes()
    );
}
