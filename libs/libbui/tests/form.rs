//! The settings form: the order Tab goes in, what it scrolls into view, and what a changed
//! description keeps.
use libbui::tree::{Flag, Node};
use libbui::widget::dialog::{Dialog, DialogEvent, Kind};
use libbui::widget::form::{Form, FormEvent, Row, Section};
use libbui::widget::list::ListItem;
use libbui::{InputState, Key, KeyInput, Rect, Theme};

const PLACE: Rect = Rect { x: 40, y: 20, w: 420, h: 160 };

fn sections(remove: bool, login: bool) -> Vec<Section> {
    let names = ["Office", "Travel"];
    vec![
        Section::new("Profile")
            .list("profile", "Profiles", names.iter().map(|n| ListItem::new(n, n)).collect(), Some(0))
            .button("add", "Add", true)
            .button("remove", "Remove", remove),
        Section::new("Desktop")
            .row(Row::field("title", "Name", 40))
            .row(Row::value("size", "Size", "1280 by 800"))
            .row(Row::choice("wallpaper", "Wallpaper", ["Dusk", "Dawn"], 0))
            .row(Row::stepper("minutes", "Minutes", 10, 1..=60))
            .row(Row::switch("login", "Open at login", login)),
    ]
}

fn form() -> Form {
    let mut form = Form::new(PLACE);
    form.set_sections(sections(false, false));
    form
}

fn tab(form: &mut Form) {
    form.key(&KeyInput::new(Key::Tab));
}

fn node(form: &Form, key: &str) -> Option<Node> {
    form.tree_nodes("form", None, PLACE, Theme::active()).into_iter().find(|n| n.key == format!("form/{key}"))
}

/// The pointer at `x`, `y`, its button up or down now and before.
fn pointer(form: &mut Form, (x, y): (i32, i32), now: bool, before: bool) -> FormEvent {
    form.update(&InputState::from_raw(x, y, now.into(), before.into(), 0))
}

fn middle(form: &Form, key: &str) -> (i32, i32) {
    let [x, y, w, h] = node(form, key).expect(key).bounds.map(|v| v as i32);
    (x + w / 2, y + h / 2)
}

#[test]
fn tab_follows_the_rows_and_a_row_below_the_fold_scrolls_into_view() {
    let mut f = form();
    assert!(f.content_height() > PLACE.h, "the form does not fit its place");
    // A value and a disabled button are not stops; a list is one.
    let order = ["profile", "add", "title", "wallpaper", "minutes", "login"];
    assert_eq!(f.stops(), order);
    for key in order.into_iter().chain(["profile"]) {
        tab(&mut f);
        assert_eq!(f.focused(), Some(key));
        if key != "profile" {
            let n = node(&f, key).unwrap_or_else(|| panic!("{key} is not reported"));
            assert_eq!(n.clip, n.bounds, "{key} is cut off when it has the keyboard");
        }
    }
    // An app with stops of its own is told when the form's end.
    assert!(!f.step(false) && f.focused().is_none());
    assert!(f.step(false) && f.focused() == Some("login"));
}

#[test]
fn a_changed_description_keeps_the_focus_and_the_text() {
    let mut f = form();
    f.focus(Some("title"));
    assert_eq!(f.key(&KeyInput::text("Desk")), FormEvent::Changed("title".into()));
    f.set_sections(sections(true, true));
    assert_eq!((f.focused(), f.text("title"), f.is_on("login")), (Some("title"), "Desk", true));
    // The stop that goes gives the keyboard up.
    f.focus(Some("remove"));
    f.set_sections(sections(false, true));
    assert_eq!(f.focused(), None);
}

/// What is typed in a password field whose key was a plain field's before is a secret: the tree
/// does not show it, and it is wiped with the others. Neither field takes the other's text.
#[test]
fn a_field_that_becomes_a_password_field_hides_and_wipes_its_text() {
    let plain = || vec![Section::new("").row(Row::field("value", "Account", 32))];
    let secret = || vec![Section::new("").row(Row::secret("value", "Password"))];
    let mut f = Form::new(PLACE);
    f.set_sections(plain());
    f.focus(Some("value"));
    f.key(&KeyInput::text("guest"));
    f.set_sections(secret());
    assert_eq!((f.focused(), f.chars("value")), (Some("value"), 0));
    f.key(&KeyInput::text("hunter2"));
    f.set_sections(secret());
    assert_eq!((f.text("value"), f.bytes("value")), ("", &b"hunter2"[..]));
    let nodes = f.tree_nodes("form", None, PLACE, Theme::active());
    assert!(!format!("{nodes:?}").contains("hunter2"), "the tree shows the password");
    assert_eq!(f.secrets().collect::<Vec<_>>(), ["value"]);
    f.set_sections(plain());
    assert_eq!((f.secrets().count(), f.chars("value")), (0, 0));
    f.set_sections(secret());
    f.key(&KeyInput::text("hunter2"));
    f.clear_secrets();
    assert_eq!(f.chars("value"), 0);
}

#[test]
fn a_control_acts_on_a_release_over_it_and_a_choice_is_picked_from_its_menu() {
    let mut f = form();
    f.set_rect(Rect { h: 600, ..PLACE });
    let place = Rect { h: 600, ..PLACE };
    let at = |f: &Form, key: &str| {
        let nodes = f.tree_nodes("form", None, place, Theme::active());
        let [x, y, w, h] = nodes.iter().find(|n| n.key == format!("form/{key}")).expect(key).bounds.map(|v| v as i32);
        (x + w / 2, y + h / 2)
    };
    let on = at(&f, "login");
    assert_eq!(pointer(&mut f, on, true, false), FormEvent::None);
    assert_eq!(pointer(&mut f, (0, 0), false, true), FormEvent::None, "a press taken back does nothing");
    pointer(&mut f, on, true, false);
    assert_eq!(pointer(&mut f, on, false, true), FormEvent::Toggled("login".into(), true));

    f.focus(Some("wallpaper"));
    f.key(&KeyInput::new(Key::Space));
    assert!(f.holds_pointer());
    f.key(&KeyInput::new(Key::Down));
    assert_eq!(f.key(&KeyInput::new(Key::Enter)), FormEvent::Chose("wallpaper".into(), 1));
    assert!(!f.holds_pointer());
}

/// What is scrolled out of view cannot be pressed where it would be.
#[test]
fn a_row_out_of_view_takes_no_press() {
    let mut f = form();
    f.focus(Some("login"));
    let on = middle(&f, "login");
    f.focus(Some("profile"));
    f.wheel(0, 100);
    assert!(node(&f, "login").is_none_or(|n| !n.flags.contains(&Flag::Visible)));
    pointer(&mut f, on, true, false);
    assert_ne!(pointer(&mut f, on, false, true), FormEvent::Toggled("login".into(), true));
}

/// A dialog goes through its form's rows and then its buttons, keeps its buttons in a short
/// window by scrolling the form, and takes no answer while the last one is worked on.
#[test]
fn a_dialog_hosts_a_form() {
    let window = Rect::new(0, 0, 600, 220);
    let mut f = Form::new(PLACE);
    let keys = ["a", "b", "c", "d", "e"];
    f.set_sections(vec![Section::new("").rows(keys.map(|k| Row::field(k, k, 10)))]);
    // One that opens on a choice shows that it has the keyboard.
    let mut asked = Form::new(PLACE);
    asked.set_sections(vec![Section::new("").rows([Row::choice("zone", "Time zone", ["UTC", "Europe/Paris"], 0)])]);
    let d = Dialog::new("Set Time Zone", "").with_form(asked).button(1, "Apply", Kind::Default).open(window, Theme::active());
    let nodes = d.tree_nodes("sheet", None, window);
    let zone = nodes.iter().find(|n| n.key.ends_with("zone")).expect("the choice");
    assert!(zone.flags.contains(&Flag::Focused), "{zone:?}");
    let mut d = Dialog::new("Ask", "").with_form(f).button(0, "Cancel", Kind::Cancel).button(1, "Apply", Kind::Default)
        .open(window, Theme::active());
    for key in keys {
        assert_eq!(d.form().and_then(Form::focused), Some(key));
        d.key(&KeyInput::new(Key::Tab));
    }
    assert_eq!((d.form().and_then(Form::focused), d.focused_button()), (None, Some(0)));
    let ok = d.button_rect(1).unwrap();
    assert!(ok.bottom() <= window.h, "Apply at {ok:?} is below the window");
    d.set_busy(Some("Working\u{2026}"));
    assert_eq!(d.key(&KeyInput::new(Key::Enter)), DialogEvent::None);
    d.set_busy(None);
    assert_eq!(d.key(&KeyInput::new(Key::Enter)), DialogEvent::Chose(1));
}
