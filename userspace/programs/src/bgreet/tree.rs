//! The login screen's UI tree. A secret field reports its length and not its text, whether
//! or not the screen shows the characters.
use crate::model::{Focus, Model, Screen, Tone};
use crate::view::{back_label, fields, submit_label, Hit, Target};
use breengel::tree::{Flag, Node, Role, Tree};
use breengel::Window;
use serde_json::{json, Value};

fn node(key: &str, parent: Option<&str>, role: Role, name: &str, value: Value, bounds: [i64; 4], flags: Vec<Flag>) -> Node {
    Node { key: key.into(), parent: parent.map(Into::into), role, name: name.into(), value, bounds, clip: bounds, flags }
}

/// The form shown, and which part of the login it is.
fn screen_key(screen: Screen) -> (&'static str, &'static str) {
    match screen {
        Screen::People => ("login", "people"),
        Screen::Password => ("login", "password"),
        Screen::Setup => ("setup", "setup"),
        Screen::Renew => ("renew", "renew"),
    }
}

/// Publish the screen with the window's next commit; `scale` turns `hits` into its pixels.
pub fn publish(win: &mut Window, model: &Model, hits: &[Hit], scale: u32) {
    let all = [0, 0, i64::from(win.width()), i64::from(win.height())];
    let bounds = |target: Target| hits.iter().find(|h| h.target == target).map(|h| h.rect.as_tree_rect().map(|n| n * i64::from(scale)));
    let flags = |focus: Focus, enabled: bool, more: &[Flag]| {
        let mut flags = vec![Flag::Visible];
        flags.extend(enabled.then_some(Flag::Enabled));
        flags.extend((model.focus == focus).then_some(Flag::Focused));
        flags.extend_from_slice(more);
        flags
    };
    let (screen, stage) = screen_key(model.screen);
    let accounts: Vec<Value> = model.accounts.iter().map(|a| json!({"login": a.login, "name": a.full_name, "uid": a.uid})).collect();
    let root = json!({
        "screen": screen,
        "stage": stage,
        "accounts": accounts,
        "people": model.people,
        "expanded": model.expanded,
        "selected": model.account().map(|a| a.login.clone()),
        "box": model.box_login,
        "focus": model.focus.key(),
        "message": model.message,
        "notice": model.notice,
        "ready": model.ready(),
        "tried": model.tried,
        "caps": model.caps,
        "pending": model.pending,
        "accepted": model.accepted,
    });
    let live = !model.busy();
    let mut children = Vec::new();
    if model.screen == Screen::People {
        children.push(node("accounts", Some("greeter"), Role::List, "Accounts", json!({"selected": model.selected}), all, flags(Focus::Accounts, live, &[])));
        for (index, account) in model.accounts.iter().enumerate() {
            let Some(r) = bounds(Target::Account(index)) else { continue };
            let mut marks = vec![Flag::Visible, Flag::Enabled];
            marks.extend((index == model.selected).then_some(Flag::Selected));
            children.push(node(&format!("account.{}", account.login), Some("accounts"), Role::Listitem, &account.full_name, json!({"login": account.login}), r, marks));
        }
    }
    for &(focus, label) in fields(model) {
        let value = json!({"secret": true, "length": model.secret(focus).map_or(0, |s| s.chars()), "hint": model.hint(focus).map(|(text, _)| text),
            "refused": model.hint(focus).is_some_and(|(_, tone)| tone == Tone::Bad)});
        let r = bounds(Target::Control(focus)).unwrap_or(all);
        children.push(node(focus.key(), Some("greeter"), Role::Textfield, label, value, r, flags(focus, live, &[Flag::Editable])));
    }
    let others = [Flag::Expanded];
    for (focus, label, enabled, more) in [
        (Focus::Others, "Other accounts", live, if model.expanded { &others[..] } else { &[] }),
        (Focus::Reveal, if model.reveal { "Hide" } else { "Show" }, live, &[]),
        (Focus::Submit, submit_label(model), model.ready(), &[]),
        (Focus::Back, back_label(model), live, &[]),
    ] {
        if let Some(r) = bounds(Target::Control(focus)) {
            children.push(node(focus.key(), Some("greeter"), Role::Button, label, json!({}), r, flags(focus, enabled, more)));
        }
    }
    win.set_tree(Tree { root: node("greeter", None, Role::Window, "Log In", root, all, vec![Flag::Enabled, Flag::Visible]), children });
}
