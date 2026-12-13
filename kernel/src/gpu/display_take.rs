pub(super) fn take(group: u64, pid: u64, vt: usize) -> Result<(), i64> {
    // Refuse before changing VT custody. Hold a transition while installing both
    // owners. Take the console lock after releasing the core lock.
    let acquired = wait_for(None, false, |c| {
        if c.display.stack.last().is_some_and(|o| o.group == group) {
            return Some(Ok(false));
        }
        if c.display.stack.len() >= 4 || c.display.stack.iter().any(|o| o.group == group) {
            return Some(Err(EBUSY));
        }
        if c.display.changing || c.display.outstanding != 0 {
            return None;
        }
        if c.display.stack.try_reserve_exact(1).is_err() {
            return Some(Err(ENOMEM));
        }
        c.display.changing = true;
        Some(Ok(true))
    }).unwrap_or(Err(ENODEV))?;
    if !acquired {
        // Repeated takeover still owes the foreground-VT check.
        return crate::console::vt::take_display(group, vt).map_err(|e| e as i64);
    }
    let _transition = Transition;
    crate::console::vt::take_display_nested(group, vt).map_err(|e| e as i64)?;
    with_core(|c| {
        c.display.stack.push(Owner {
            group,
            pid,
            mode: c.display.mode,
            last: None,
        });
        publish_owner(c);
    });
    Ok(())
}
