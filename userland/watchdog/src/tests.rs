use super::*;
#[test]
fn actual_timeout_and_close() {
    let mut events = Vec::new();
    let mut opts = Settings::default();
    opts.configure(b"realtime = yes\npriority = 1\nmax-load-1 = 24\ninterval = 4\nwatchdog-timeout = 10\nwatchdog-device = /tmp/\xff\n")
        .unwrap();
    assert_eq!(opts.device.as_bytes(), b"/tmp/\xff");
    opts.loops = Some(2);
    drive(
        &opts,
        |event| {
            events.push(event);
            Ok(9)
        },
        |_| Ok(false),
    )
    .unwrap();
    assert_eq!(
        events,
        [Event::Set(10), Event::Feed, Event::Feed, Event::Close]
    );
    events.clear();
    assert!(drive(
        &opts,
        |event| {
            events.push(event);
            Ok(3)
        },
        |_| Ok(false)
    )
    .is_err());
    assert_eq!(events, [Event::Set(10), Event::Close]);
}
