/// The kernel write adapter must return the admitted prefix even when it
/// records each accepted event. The queue behavior itself runs in the caller's
/// test through event_admission::push.
pub fn verify() {
    let events = include_str!("../../kernel/src/window/events.rs");
    assert!(events.contains("super::event_admission::push(&mut self.queue, limits::EVENT_RING, event)"));
    let ops = include_str!("../../kernel/src/window/ops.rs");
    let write = ops.split_once("pub fn write_events(").unwrap().1.split("\n}\n").next().unwrap();
    let compact: String = write.split_whitespace().collect();
    let predicate = compact
        .split_once("events.into_iter().take_while(|e|").unwrap().1
        .split_once(").count()").unwrap().0;
    // Trace publication follows admission and cannot turn a refusal into
    // another attempt or count a refused event as queued.
    assert!(
        predicate == "w.ring.try_push(*e)"
            || predicate == "{letaccepted=w.ring.try_push(*e);ifaccepted{super::pipeline::record(3,wr.id,0,e.serial);}accepted}",
        "write_events does not stop at the first refused event: {predicate}"
    );
    assert!(compact.ends_with("waits.events.notify_all();Ok(queuedasu64)"));
}
