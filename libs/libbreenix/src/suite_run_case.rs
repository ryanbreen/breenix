//! Case boundary for configuration, display custody and control diagnostics.
use super::{config, control, emit, heap_case, plain, run_case_body, with_note, Case, Feed, Outcome, Screen};

pub(super) fn run_case(case: &Case, limit_ms: u64, suite: &str, name: &str, gui: bool, screen: &mut Screen, feed: &mut Feed) -> Outcome {
    let snapshot = if gui {
        match config::Snapshot::capture() {
            Ok(snapshot) => Some(snapshot),
            Err(msg) => return Outcome::Fail { ms: 0, msg },
        }
    } else { None };
    let controls = if gui || (suite == "libc" && name == "dirent-glob/readdir-many")
        || (suite == "files-io" && matches!(name,
            "descriptors/unlink-reclaim" | "metadata/ftruncate-large"
                | "metadata/ftruncate-large-open" | "metadata/statfs-allocation"))
    {
        match control::Scope::new() {
            Ok(scope) => Some(scope),
            Err(msg) => return Outcome::Fail { ms: 0, msg },
        }
    } else { None };
    let session = gui && case.supervisor.is_some();
    let heap_epoch = if matches!(suite, "breengel" | "gui-apps") { heap_case(0) } else { 0 };
    let outcome = (|| {
        if session {
            if let Err(msg) = screen.release_for_session() { return Outcome::Fail { ms: 0, msg }; }
        }
        let outcome = run_case_body(case, limit_ms, suite, name, gui, screen, feed);
        if session {
            if let Err(note) = screen.reclaim_after_session() { return with_note(outcome, &note); }
        }
        outcome
    })();
    let outcome = match snapshot.map(config::Snapshot::verify_restore).transpose() {
        Err(note) => match outcome {
            Outcome::Pass { ms } => Outcome::Fail { ms, msg: plain(&note) },
            Outcome::Fail { ms, msg } => with_note(Outcome::Fail { ms, msg: note }, &msg),
            Outcome::Skip { msg } => with_note(Outcome::Fail { ms: 0, msg: note }, &msg),
        },
        Ok(_) => outcome,
    };
    if heap_epoch != 0 {
        heap_case((heap_epoch << 1) | u64::from(matches!(outcome, Outcome::Fail { .. })));
    }
    if let Some(controls) = controls {
        for line in controls.failure_records(suite, name, matches!(outcome, Outcome::Fail { .. })) { emit(&line); }
        for line in controls.report(suite, name) { emit(&line); }
        for line in controls.phases(suite, name) { emit(&line); }
    }
    outcome
}
