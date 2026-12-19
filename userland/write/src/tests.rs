use super::*;
use std::os::{
    fd::{AsFd, AsRawFd},
    unix::fs::PermissionsExt,
};
use std::{ffi::OsStr, fs};

#[test]
fn private_terminal_obeys_mesg_and_receives_bytes() {
    let (mut master, slave) = bu_sys::process::terminal_pair().unwrap();
    let line = bu_sys::identity::session::terminal_name(slave.as_raw_fd()).unwrap();
    let record = Record {
        kind: db::USER,
        user: b"u\xff".to_vec(),
        line: OsStr::new(&line).as_bytes().to_vec(),
        ..Default::default()
    };
    let records = [record];
    let target = &records[0];
    let select = |line| select_terminal(&records, &target.user, line, false, Some(slave.as_fd()));
    slave
        .set_permissions(fs::Permissions::from_mode(0o600))
        .unwrap();
    assert!(select(None).is_err());
    slave
        .set_permissions(fs::Permissions::from_mode(0o620))
        .unwrap();
    assert!(select(Some(b"../tty")).is_err());
    let (_peer, source) = bu_sys::process::terminal_pair().unwrap();
    source
        .set_permissions(fs::Permissions::from_mode(0o600))
        .unwrap();
    let deliver = |root| select_terminal(&records, &target.user, None, root, Some(source.as_fd()));
    assert!(deliver(true).is_ok());
    assert!(deliver(false).is_err());
    let (mut tty, _, _) = select(Some(&target.line)).unwrap();
    let input = (&b"a\xff\x1b[31m\x9b\xc2\x9b\xe7"[..]).chain(&b"\x95\x8c\n"[..]);
    copy_message(&mut tty, input).unwrap();
    // A PTY can discard unread output when the last slave closes.
    bu_sys::nonblocking(master.as_fd()).unwrap();
    let mut buf = [0; 128];
    let mut bytes = Vec::new();
    loop {
        match master.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => bytes.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) => panic!("{e}"),
        }
    }
    assert_eq!(bytes, b"a\\377^[[31m\\233\\302\\233\xe7\x95\x8c\r\nEOF\r\n");
}

#[test]
fn alert_rings_the_recipient_terminal() {
    assert_eq!(message::printable(b"b\x07c"), b"b\x07c");
}

#[test]
fn chooses_most_recent_of_writable_logins() {
    let mut records = [Record::default(), Record::default()];
    for (r, line) in records.iter_mut().zip([b"tty1", b"tty2"]) {
        r.kind = db::USER;
        r.user = b"fixture".to_vec();
        r.line = line.to_vec();
    }
    let choose = |line| {
        choose_login(&records, b"fixture", line, |r| {
            Some((r.line.clone(), if r.line == b"tty1" { 2 } else { 3 }))
        })
        .unwrap()
    };
    assert_eq!(choose(None).0, b"tty2");
    assert_eq!(choose(Some(b"tty1")).0, b"tty1");
}
