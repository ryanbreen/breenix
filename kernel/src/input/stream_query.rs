/// Return one terminal source outcome, using the same client rejection view as try_ledger().
pub fn outcome(serial: u64) -> Option<Disposition> {
    let mut d = {
        let mut state = STATE.lock();
        row_mut(&mut state.ledger, serial)?.outcome?
    };
    if d.disposition == disposition::DELIVERED {
        let reg = crate::window::REGISTRY.lock();
        if let Some(w) = reg.windows.get(&d.window) {
            if w.meta.rejected[..(w.meta.rejected_count as usize).min(8)].contains(&serial) {
                d.disposition = disposition::CLIENT_REJECTED;
            }
        }
    }
    Some(d)
}

/// A snapshot of source outcomes; pending gaps are deliberately absent.
pub fn try_ledger() -> Result<alloc::string::String, i32> {
    use core::fmt::Write;
    let rows = {
        let state = STATE.lock();
        let mut rows = Vec::new();
        rows.try_reserve_exact(state.ledger.len()).map_err(|_| ENOMEM)?;
        rows.extend(state.ledger.iter().filter_map(|row| row.outcome.map(|d| (row.event.serial, d))));
        rows
    };
    let mut out = alloc::string::String::new();
    out.try_reserve_exact(rows.len() * 96).map_err(|_| ENOMEM)?;
    for (serial, mut d) in rows {
        if d.disposition == disposition::DELIVERED {
            let reg = crate::window::REGISTRY.lock();
            if let Some(w) = reg.windows.get(&d.window) {
                if w.meta.rejected[..(w.meta.rejected_count as usize).min(8)].contains(&serial) {
                    d.disposition = disposition::CLIENT_REJECTED;
                }
            }
        }
        let name = match d.disposition {
            1 => "wm-handled",
            2 => "delivered",
            3 => "rejected",
            4 => "client-rejected",
            _ => "lost",
        };
        let why = match d.reason {
            0 => "none",
            1 => "no-focus",
            2 => "minimized",
            3 => "not-selected",
            4 => "stale-scene",
            5 => "target-gone",
            6 => "grab",
            7 => "stale-layout",
            8 => "gesture-cancelled",
            9 => "overflow",
            10 => "ring-full",
            11 => "compositor-died",
            _ => "seat-revoked",
        };
        let _ = writeln!(out, "{serial} {name} {} {why}", d.window);
    }
    Ok(out)
}
