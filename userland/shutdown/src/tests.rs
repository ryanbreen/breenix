use super::*;
#[test]
fn countdown() {
    assert_eq!(minutes(b"now", 30), Some(0));
    assert_eq!(minutes(b"+5", 30), Some(5));
    assert_eq!(minutes(b"+1:01", 30), Some(61));
    assert_eq!(minutes(b"0:02", 1439), Some(3));
    for bad in [
        b"24:00".as_slice(),
        b"+2:60",
        b"+",
        b"1:1",
        b"+99999999999999999999999",
    ] {
        assert_eq!(minutes(bad, 0), None);
    }
}
#[test]
fn action_and_warning_only() {
    let parse = |s: &str| Options::parse(s.split_whitespace().map(OsString::from)).unwrap();
    assert_eq!(parse("-r +5").request(), Some("shutdown reboot"));
    assert_eq!(parse("-hP now").request(), Some("shutdown poweroff"));
    assert_eq!(parse("-h now").request(), Some("shutdown halt"));
    assert_eq!(parse("-kr now").request(), None);
    assert_eq!(parse("-c").request(), None);
}

#[test]
fn cancellation_releases_login_block() {
    let base = std::env::temp_dir().join(format!("d3-{}", std::process::id()));
    std::fs::create_dir(&base).unwrap();
    let socket = base.join("cancel");
    let block = base.join("nologin");
    let opts = Options::parse(["-r", "+5"].into_iter().map(OsString::from)).unwrap();
    let mut peer = None;
    let result = wait_for_cancel(&opts, &base, &socket, &block, |left| {
        assert_eq!(left, 5);
        assert!(block.is_file());
        peer = Some(UnixStream::connect(&socket).unwrap());
    })
    .unwrap();
    assert!(result);
    let mut ack = [0];
    std::io::Read::read_exact(&mut peer.unwrap(), &mut ack).unwrap();
    assert_eq!(ack, *b"1");
    assert!(!block.exists() && !socket.exists());
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn modifier_without_halt_is_a_usage_error() {
    let err = Options::parse(["-kP", "now"].into_iter().map(OsString::from))
        .err()
        .unwrap();
    let usage = err
        .get_ref()
        .and_then(|e| e.downcast_ref::<Usage>())
        .unwrap();
    assert_eq!(
        usage.0,
        "-H and -P flags can only be used along with -h flag."
    );
}
