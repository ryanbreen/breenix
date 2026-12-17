pub(super) fn back(group: u64) -> Result<(), i64> {
    let _transition = Transition::acquire(None)?;
    let removed = with_core(|c| {
        if !owner(group) {
            return Err(EPERM);
        }
        let o = c.display.stack.pop().ok_or(EPERM)?;
        Ok(o)
    })
    .ok_or(ENODEV)??;
    match restore() {
        Ok(()) => {
            if with_core(|c| !c.display.stack.is_empty()).unwrap_or(false) {
                crate::console::vt::give_back_display();
            }
            with_core(|c| {
                publish_owner(c);
                if let Some(b) = removed.last {
                    c.unhold(b.id);
                }
            });
            Ok(())
        }
        Err(e) => {
            with_core(|c| {
                c.display.stack.push(removed);
                c.display.known = false;
                super::console::request_restore(c.display.owner_sequence);
            });
            Err(e)
        }
    }
}

/// Remove an ended owner and ask the render thread to restore a displaced frame.
pub(super) fn ended(c: &mut Core, group: u64) {
    let was_top = c.display.stack.last().is_some_and(|o| o.group == group);
    if let Some(i) = c.display.stack.iter().position(|o| o.group == group) {
        let o = c.display.stack.remove(i);
        if let Some(b) = o.last {
            c.unhold(b.id);
        }
        if was_top {
            publish_owner(c);
            c.display.known = false;
            super::console::request_restore(c.display.owner_sequence);
        }
    }
}

pub(super) fn restore() -> Result<(), i64> {
    let owned = with_core(|c| !c.display.stack.is_empty()).unwrap_or(false);
    let Some(_presentation) = crate::console::vt::Presentation::begin(owned) else {
        // The foreground console retains scanout until the graphics VT returns.
        return Ok(());
    };
    // An owner that has not presented yet was shown what was on the screen when it took
    // custody: the frame of the nearest owner below it that presented.
    let (saved, current, owned) = with_core(|c| {
        let current = c.display.binding.filter(|_| c.display.known);
        (c.display.stack.iter().rev().find_map(|o| o.last), current, !c.display.stack.is_empty())
    })
    .unwrap_or((None, None, false));
    // The selection belongs to the owner; the saved frame retains its own extent.
    let (mode, current_mode) = with_core(|c| (
        c.display.stack.last().map_or(super::screen::mode_index(), |o| o.mode), c.display.mode))
        .ok_or(ENODEV)?;
    if mode == current_mode && saved.is_some_and(|b| current.is_some_and(|c| c.id == b.id)) {
        return Ok(());
    }
    activate_mode(mode)?;
    match saved {
        Some(b) => super::screen::bind_saved(b),
        // No owner on the stack has presented: the kernel's screen as it was left.
        None if owned => super::screen::show_saved(),
        // No owner: the screen console has the display again (ruling F25).
        None => super::screen::restore(),
    }
}
