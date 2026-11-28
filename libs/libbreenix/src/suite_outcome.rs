//! Publish a judged case and retain its reason when the display can use it.

#[derive(Default)]
pub(super) struct Counts {
    pub(super) passed: usize,
    pub(super) failed: usize,
    pub(super) skipped: usize,
}

pub(crate) enum Outcome {
    Pass { ms: u64 },
    Fail { ms: u64, msg: String },
    Skip { msg: String },
}

pub(crate) enum State {
    Pending,
    Running,
    Done(Outcome),
}

pub(super) struct ReasonPanels {
    pub(super) gui: bool,
    pub(super) text: bool,
    pub(super) deferred: bool,
}

pub(super) fn publish_outcome(
    counts: &mut Counts,
    line: &str,
    mut outcome: Outcome,
    panels: ReasonPanels,
    emit: impl FnOnce(&str),
) -> State {
    match &outcome {
        Outcome::Pass { .. } => counts.passed += 1,
        Outcome::Fail { .. } => counts.failed += 1,
        Outcome::Skip { .. } => counts.skipped += 1,
    }
    emit(line);
    // GPU tiles consume only status. The serial record already owns the reason.
    if !(panels.gui || panels.text || panels.deferred) {
        if let Outcome::Fail { msg, .. } | Outcome::Skip { msg } = &mut outcome {
            *msg = String::new();
        }
    }
    State::Done(outcome)
}
