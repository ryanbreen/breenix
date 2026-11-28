//! Startup timing and receipt publication, shared by desktop and kiosk.
use super::{check, first_window, monotonic_ns, CaseResult, Session};

pub(super) fn start(kiosk: bool) -> CaseResult {
    let began = monotonic_ns()?;
    let mut session = if kiosk { Session::kiosk()? } else { Session::desktop()? };
    let connected = monotonic_ns()? - began;
    let result = first_window(&mut session, "startup app", began + 2_000_000_000);
    let elapsed = monotonic_ns()? - began;
    println!("{}", libuitest::startup::phase_line(&session.startup_times()));
    breenix_suite::suite::value("startup", elapsed as i64, "ns", Some((0, 2_000_000_000)));
    let composited = result.is_ok();
    check(libuitest::startup::verdict(elapsed, composited), &format!(
        "first composited app failed or took {elapsed} ns; bound=2000000000; result={result:?}; connected_ns={connected}; stages={}",
        std::fs::read_to_string("/proc/breenix/stage-composites").unwrap_or_else(|e| e.to_string())))?;
    session.teardown()?;
    Ok(())
}
