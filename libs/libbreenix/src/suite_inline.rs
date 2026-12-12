fn screen_ms_since(start: Option<i128>) -> u64 {
    match (start, monotonic_ns()) {
        (Some(start), Some(now)) if now >= start => screen::elapsed_ns(start as u64, now as u64) / 1_000_000,
        _ => 0,
    }
}

/// Run a case in this process (the case's forked child).
fn run_inline(case: &Case) -> Outcome {
    screen::enter_case();
    let start = monotonic_ns();
    let result = (case.run)();
    let ms = screen_ms_since(start);
    let result = result.and(publish_judged()).and(publish_input()).and(publish_values());
    match result {
        Ok(()) => Outcome::Pass { ms },
        Err(CaseError::Fail(msg)) => Outcome::Fail { ms, msg: plain(&msg) },
        Err(CaseError::Skip(msg)) => Outcome::Skip { msg: plain(&msg) },
    }
}
