use super::*;

#[test]
fn sends_to_an_active_private_pty() {
    use std::os::fd::AsRawFd;
    let (mut master, slave) = bu_sys::process::terminal_pair().unwrap();
    let line = bu_sys::identity::session::terminal_name(slave.as_raw_fd()).unwrap();
    let record = db::Record {
        kind: db::USER,
        user: b"fixture".to_vec(),
        line: OsStr::new(&line).as_bytes().to_vec(),
        ..Default::default()
    };
    let (file, _) = tty::terminal(&record, true).unwrap();
    send(file, b"announcement\xff", Duration::from_secs(1)).unwrap();
    bu_sys::nonblocking(master.as_fd()).unwrap();
    let mut bytes = [0; 13];
    master.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, b"announcement\xff");
}

#[test]
fn banner_privilege_and_terminal_lines() {
    let body = [b"a".repeat(78), b"\xffb\n\x1b".to_vec()].concat();
    let msg = render(&body, true, true);
    assert!(!msg.windows(9).any(|s| s == b"Broadcast"));
    let rows: Vec<_> = msg
        .split(|&b| b == b'\n')
        .filter(|s| !s.is_empty())
        .collect();
    assert!(rows.iter().all(|s| s.len() == 80 && s[79] == b'\r'));
    assert!(rows.iter().any(|s| s[78] == b'\\'));
    assert!(rows.iter().any(|s| s.starts_with(b"377b ")));
    assert!(rows.iter().any(|s| s.starts_with(b"^[ ")));
    assert!(render(b"x", true, false)
        .windows(9)
        .any(|s| s == b"Broadcast"));
}

#[test]
fn wraps_at_terminal_columns_without_splitting_scalars() {
    let body = [b"a".repeat(78), "界é".as_bytes().to_vec()].concat();
    let output = render(&body, true, true);
    let expected = format!("{} \r\n界é{}\r\n", "a".repeat(78), " ".repeat(76));
    assert!(output
        .windows(expected.len())
        .any(|s| s == expected.as_bytes()));
}

#[test]
fn elevated_file_access_is_refused() {
    let path = OsStr::new(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
    assert!(message(&[path], true).is_err());
    assert_eq!(
        message(&[path], false).unwrap(),
        include_bytes!("../Cargo.toml")
    );
    assert_eq!(
        message(&[OsStr::from_bytes(b"\xff"), path], true).unwrap(),
        [b"\xff ".as_slice(), path.as_bytes()].concat()
    );
}
