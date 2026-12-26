//! Finish an interrupted save, which Space on the question's Replace starts, before sending an
//! ordinary input action.
use libuitest::input::Modifier;
use serde_json::Value;

pub(super) trait SaveFlow {
    fn key_wait_node(
        &mut self,
        code: u16,
        modifiers: &[Modifier],
        node: &str,
        predicate: fn(&Value) -> bool,
    ) -> Result<(), String>;
    fn key(&mut self, code: u16, modifiers: &[Modifier]) -> Result<(), String>;
    fn wait_node(&mut self, node: &str, predicate: fn(&Value) -> bool) -> Result<(), String>;
}

pub(super) fn finish(
    app: &mut impl SaveFlow,
    join_recovery: impl FnOnce() -> Result<(), String>,
    disarm_recovery: impl FnOnce(),
    mut phase: impl FnMut(&str),
) -> Result<(), String> {
    let key_result = app.key_wait_node(57, &[], "status", |value| {
        value["dirty"] == true
            && value["message"]
                .as_str()
                .is_some_and(|message| !message.is_empty() && message != "Saved")
    });
    if key_result.is_ok() {
        phase("ui-status");
    }
    join_recovery()?;
    phase("watcher-done");
    disarm_recovery();
    key_result?;
    app.key(25, &[])?;
    app.wait_node("status", |value| {
        value["tool"] == "pencil" && value["dirty"] == true
    })
}
