// The final panel's bounded reason slots are initialized before the baseline,
// like its state table and display. Unused slots stay owned until the panel ends.
fn panel_reason_storage(states: &[Vec<State>], textual: bool) -> Vec<Vec<String>> {
    if !textual { return Vec::new(); }
    states.iter().map(|cases| cases.iter().map(|_| String::with_capacity(MSG_MAX)).collect()).collect()
}

fn retain_panel_reason(state: &mut State, slot: &mut String) {
    if let State::Done(Outcome::Fail { msg, .. } | Outcome::Skip { msg }) = state {
        let mut reason = std::mem::take(slot);
        reason.push_str(msg);
        *msg = reason;
    }
}
