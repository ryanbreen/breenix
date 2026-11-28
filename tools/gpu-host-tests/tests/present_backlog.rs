#[test]
fn present_preserves_retirement_slots_when_the_device_queue_is_full() {
    // A full device leaves both requests in the backlog. The admission guard
    // must cover both before either request or its display state is published.
    let source = include_str!("../../../kernel/src/gpu/display.rs");
    let present = source.split_once("fn present_as(").unwrap().1;
    let (admission, queued) = present.split_once("c.display.sent += 1").unwrap();
    assert!(
        admission.contains("if c.reserve_backlog(2).is_err() {\n            return Some(Err(ENOMEM));"),
        "PRESENT can spend retirement slots when neither request can drain"
    );
    let before_flush = queued.split_once("c.flush();").unwrap().0;
    assert!(before_flush.contains("c.backlog.push_back((epoch, bind));"));
    assert!(before_flush.contains("c.backlog.push_back((epoch, flush));"));
}
