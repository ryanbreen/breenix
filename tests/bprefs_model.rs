//! Preferences on the host: the About parsers, the Users rows, which buttons each caller is
//! offered, how a sheet validates and builds the helper request, and what the window's keys and
//! pointer reach. The window is driven as the app drives it and read through its UI tree.
// The modules are the app's own; the live reads that use the rest of them are in bprefs.rs,
// which this test does not build.
#![allow(dead_code)]
#[path = "../userspace/programs/src/bprefs/about.rs"]
mod about;
#[path = "../userspace/programs/src/bprefs/app.rs"]
mod app;
#[path = "../userspace/programs/src/bprefs/datetime.rs"]
mod datetime;
#[path = "../userspace/programs/src/bprefs_helper/netconf.rs"]
mod netconf;
#[path = "../userspace/programs/src/bprefs/network.rs"]
mod network;
#[path = "../userspace/programs/src/network_time.rs"]
mod network_time;
#[path = "../userspace/programs/src/bprefs_helper/rules.rs"]
mod rules;
#[path = "../userspace/programs/src/bprefs_helper/timeconf.rs"]
mod timeconf;
#[path = "../userspace/programs/src/bprefs/view.rs"]
mod view;
#[path = "../userspace/programs/src/bprefs_helper/wire.rs"]
mod wire;

use app::{App, Button, Loaded, NetBlock, Pane, Sheet, Users, NET_BUTTONS, PANES, TIME_BUTTONS};
use libbui::tree::{Flag, Node};
use libbui::{InputState, Key, KeyInput};
use rules::Refusal;
use view::{Prefs, WINDOW};
use wire::Op;

const PASSWD: &[u8] = b"root:x:0:0:root:/root:/bin/sh\n\
sam:x:1000:1000:Sam Q,Room 2:/home/sam:/bin/bsh\n\
ua:x:2001:2001::/home/ua:/bin/bsh\n\
odd\xff:x:2002:2002::/home/odd:/bin/bsh\n\
daemon:x:2:2::/:/bin/false\n";
const GROUP_ONE_ADMIN: &[u8] = b"root:x:0:\nwheel:x:10:sam\n";
const GROUP_TWO_ADMINS: &[u8] = b"root:x:0:\nwheel:x:10:sam,ua\n";

fn app_of(uid: u32, pane: Pane, passwd: &[u8], group: &[u8]) -> App {
    App::new(uid, pane, Loaded::Failed("not read".into()), Loaded::Ready(Users::new(uid, passwd.to_vec(), group.to_vec())))
}
/// The window with the Users pane, as it opens.
fn users(uid: u32, group: &[u8]) -> Prefs {
    shown(app_of(uid, Pane::Users, PASSWD, group))
}
/// The window over `app`, drawn: a press counts once the window shows what it is for.
fn shown(app: App) -> Prefs {
    let mut prefs = Prefs::new(app);
    redraw(&mut prefs);
    prefs
}
fn redraw(prefs: &mut Prefs) {
    prefs.shows();
}

fn select(app: &mut App, login: &str) {
    app.selected = match &app.users {
        Loaded::Ready(users) => users.rows.iter().position(|r| r.login == login).expect("listed"),
        Loaded::Failed(e) => panic!("{e}"),
    };
}
/// The Users pane with `login`'s account selected.
fn users_at(uid: u32, group: &[u8], login: &str) -> Prefs {
    let mut app = app_of(uid, Pane::Users, PASSWD, group);
    select(&mut app, login);
    shown(app)
}

fn key(prefs: &mut Prefs, key: Key) {
    prefs.key(&KeyInput::new(key));
}
/// Tab to the stop `to`.
fn go(prefs: &mut Prefs, to: &str) {
    for _ in 0..30 {
        if prefs.focused() == to {
            return;
        }
        key(prefs, Key::Tab);
    }
    panic!("Tab does not reach {to}");
}
/// The stops Tab visits in one round.
fn chain(prefs: &mut Prefs) -> Vec<String> {
    let first = prefs.focused().to_string();
    let mut stops = vec![first.clone()];
    loop {
        key(prefs, Key::Tab);
        if prefs.focused() == first {
            return stops;
        }
        stops.push(prefs.focused().into());
        assert!(stops.len() < 30, "{stops:?}");
    }
}
/// Tab to the pane's button `at` and press it.
fn press(prefs: &mut Prefs, at: &str) {
    go(prefs, at);
    key(prefs, Key::Enter);
}
fn type_into(prefs: &mut Prefs, entry: &str, text: &str) {
    go(prefs, entry);
    prefs.key(&KeyInput::text(text));
}
/// Replace what is in `entry`.
fn retype(prefs: &mut Prefs, entry: &str, text: &str) {
    go(prefs, entry);
    prefs.key(&KeyInput { ctrl: true, ..KeyInput::text("a") });
    prefs.key(&KeyInput::text(text));
}

fn sheet(prefs: &Prefs) -> &Sheet {
    prefs.app.sheet.as_ref().expect("a sheet is open")
}
fn entries(prefs: &Prefs) -> Vec<&'static str> {
    sheet(prefs).entries.iter().map(|e| e.key).collect()
}
fn secrets_wiped(prefs: &Prefs) -> bool {
    let sheet = sheet(prefs);
    sheet.entries.iter().filter(|e| e.secret).all(|e| sheet.entry(e.key).is_empty())
}

fn node(prefs: &Prefs, key: &str) -> Node {
    prefs.tree().children.into_iter().find(|n| n.key == key).unwrap_or_else(|| panic!("no node {key}"))
}
fn middle(prefs: &Prefs, key: &str) -> (i32, i32) {
    let [x, y, w, h] = node(prefs, key).bounds.map(|v| v as i32);
    (x + w / 2, y + h / 2)
}
/// The pointer, with its button down or up now and before.
fn point(prefs: &mut Prefs, (x, y): (i32, i32), now: bool, before: bool) {
    prefs.pointer(&InputState::from_raw(x, y, now.into(), before.into(), 0));
}
fn click(prefs: &mut Prefs, at: (i32, i32)) {
    point(prefs, at, true, false);
    point(prefs, at, false, true);
}

/// The request the open sheet makes, whose helper then finishes well.
fn granted(prefs: &mut Prefs) -> (Op, Vec<Vec<u8>>) {
    assert!(std::mem::take(&mut prefs.app.submit), "{:?}", sheet(prefs).dialog.error());
    let run = prefs.app.run().expect("request");
    let request = (run.op, run.fields.iter().map(|f| f.to_vec()).collect());
    prefs.app.started();
    prefs.app.finished(Ok(()));
    prefs.refresh();
    redraw(prefs);
    request
}
fn fields(fields: &[&[u8]]) -> Vec<Vec<u8>> {
    fields.iter().map(|f| f.to_vec()).collect()
}

#[test]
fn about_reads_the_memory_total_and_processors_exactly() {
    let meminfo = "MemTotal:        2015232 kB\nMemFree:  10 kB\n";
    assert_eq!(about::memory_total_kb(meminfo), Some(2_015_232));
    assert_eq!(about::memory_total_kb("MemTotal: 12 MB\n"), None);
    assert_eq!(about::memory_total_kb("MemFree: 1 kB\n"), None);
    assert_eq!(about::processor_count("processor\t: 0\nmodel: x\n\nprocessor\t: 1\n"), 2);
    assert_eq!(about::first_line("Breenix version 1\nmore\n"), "Breenix version 1");
    let release = about::kernel_release("Breenix version 6.12.0-breenix (kernel) (rustc nightly) #1 commit=407c1b722fadfa714");
    assert_eq!(release.version.as_deref(), Some("6.12.0"));
    assert_eq!(release.build.as_deref(), Some("407c1b722fad"));
    assert_eq!(release.toolchain.as_deref(), Some("rustc nightly"));
    assert_eq!(about::kernel_release("Linux-ish line"), about::Release::default());
}

#[test]
fn users_lists_user_accounts_with_their_raw_names() {
    let app = app_of(1000, Pane::Users, PASSWD, GROUP_ONE_ADMIN);
    let Loaded::Ready(users) = &app.users else { panic!("users read") };
    let logins: Vec<&str> = users.rows.iter().map(|r| r.login.as_str()).collect();
    assert_eq!(logins, ["sam", "ua", "odd\u{fffd}"]);
    assert_eq!(users.rows[0].full_name, "Sam Q");
    assert!(users.rows[0].admin && !users.rows[1].admin);
    // A name that is not UTF-8 reaches the helper as passwd holds it.
    assert_eq!(users.rows[2].name, b"odd\xff");
    assert!(users.me_admin);
}

/// Ruling DEV-628(3)(d): the pane opens on your own account, whose card offers Change Password;
/// another account's card offers Set Password, and the button not drawn leaves the Tab chain.
#[test]
fn the_selection_starts_on_your_account_and_its_card_offers_the_right_password_button() {
    let mut prefs = users(2001, GROUP_TWO_ADMINS);
    assert_eq!(prefs.app.selected_row().map(|r| r.login.as_str()), Some("ua"));
    assert!(chain(&mut prefs).contains(&"change-password".into()));
    assert!(!node(&prefs, "set-password").flags.contains(&Flag::Visible), "reported, though it is not drawn");
    let mut prefs = users_at(2001, GROUP_TWO_ADMINS, "sam");
    let stops = chain(&mut prefs);
    assert!(stops.contains(&"set-password".into()) && !stops.contains(&"change-password".into()), "{stops:?}");
    // root is not listed: the selection starts on the first account.
    assert_eq!(users(0, GROUP_ONE_ADMIN).app.selected, 0);
}

/// In the window as it opens, each pane's controls show whole, without scrolling. In a client
/// 600 pixels high at 2x, 300 logical units, each one Tab reaches shows whole once it has the
/// keyboard (ruling DEV-635(2)(c)), and so do the Add User sheet's.
#[test]
fn every_control_shows_whole_when_the_window_opens_or_when_it_has_the_keyboard() {
    let whole = |prefs: &Prefs, key: &str, what: &str| {
        let n = node(prefs, key);
        assert!(n.flags.contains(&Flag::Visible) && n.clip == n.bounds, "{what}: {key} at {:?} shows {:?}", n.bounds, n.clip);
    };
    let accounts: String = (0..8).map(|i| format!("u{i}:x:{}:{}::/home/u{i}:/bin/bsh\n", 1000 + i, 1000 + i)).collect();
    let passwd = format!("root:x:0:0:root:/root:/bin/sh\n{accounts}");
    let many = |uid, selected| {
        let mut app = app_of(uid, Pane::Users, passwd.as_bytes(), b"root:x:0:\nwheel:x:10:u0\n");
        app.selected = selected;
        shown(app)
    };
    let nets = || net(0, ["eth0", "eth1", "eth2", "eth3"].map(iface).to_vec());
    for mut prefs in [users(1000, GROUP_ONE_ADMIN), users(0, GROUP_ONE_ADMIN), net(1000, vec![iface("eth0")]), time(0, false), time(1000, true)] {
        for stop in chain(&mut prefs).iter().filter(|s| *s != "users") {
            // The pane fits, so the focus does not scroll it.
            whole(&prefs, stop, "as it opens");
        }
    }
    for width in [760, 600] {
        for mut prefs in [many(1000, 0), many(1000, 7), many(0, 7), nets(), time(0, false), time(1000, true)] {
            prefs.layout((width, 300));
            for stop in chain(&mut prefs) {
                go(&mut prefs, &stop);
                if stop == "users" || stop == "interfaces" {
                    // The list may be longer than the window: its selected row shows.
                    let row = if stop == "users" { format!("users/u{}", prefs.app.selected) } else { "interfaces/eth0".into() };
                    whole(&prefs, &row, "a short window");
                } else {
                    whole(&prefs, &stop, "a short window");
                }
            }
        }
        let mut prefs = many(1000, 0);
        press(&mut prefs, "add-user");
        prefs.layout((width, 300));
        let stops = chain(&mut prefs);
        assert_eq!(stops.len(), 8, "five entries, the box, and two buttons: {stops:?}");
        for stop in stops {
            go(&mut prefs, &stop);
            whole(&prefs, &stop, "a short window's sheet");
        }
    }
}

#[test]
fn a_standard_user_is_offered_only_their_own_password() {
    let mut prefs = users(2001, GROUP_ONE_ADMIN);
    assert_eq!(prefs.app.disabled(Button::ChangePassword), None);
    for button in [Button::AddUser, Button::SetPassword, Button::Admin, Button::Remove] {
        assert_eq!(prefs.app.disabled(button), Some(Refusal::NotAdmin), "{button:?}");
    }
    assert_eq!(chain(&mut prefs), ["panes", "users", "change-password"]);
    let at = middle(&prefs, "remove-user");
    click(&mut prefs, at);
    prefs.app.press(Button::Remove);
    assert!(prefs.app.sheet.is_none(), "a disabled button opens nothing");
}

#[test]
fn the_last_administrator_and_yourself_are_protected() {
    let disabled = |uid, group: &[u8], login: &str, button| {
        let mut app = app_of(uid, Pane::Users, PASSWD, group);
        select(&mut app, login);
        app.disabled(button)
    };
    assert_eq!(disabled(1000, GROUP_ONE_ADMIN, "sam", Button::Remove), Some(Refusal::Yourself));
    assert_eq!(disabled(1000, GROUP_ONE_ADMIN, "sam", Button::Admin), Some(Refusal::LastAdmin));
    assert_eq!(disabled(1000, GROUP_ONE_ADMIN, "sam", Button::SetPassword), None);
    assert_eq!(disabled(1000, GROUP_ONE_ADMIN, "ua", Button::Remove), None);
    assert_eq!(disabled(1000, GROUP_ONE_ADMIN, "ua", Button::Admin), None);
    assert_eq!(disabled(0, GROUP_ONE_ADMIN, "sam", Button::Remove), Some(Refusal::LastAdmin));
    assert_eq!(disabled(0, GROUP_TWO_ADMINS, "sam", Button::Remove), None);
    assert_eq!(disabled(0, GROUP_TWO_ADMINS, "sam", Button::Admin), None);
}

#[test]
fn root_is_an_administrator_without_a_password_field() {
    let mut prefs = users_at(0, GROUP_ONE_ADMIN, "ua");
    press(&mut prefs, "remove-user");
    assert!(entries(&prefs).is_empty());
    // Removing is destructive: Cancel is its default button, so Return presses Cancel.
    assert_eq!(prefs.focused(), "cancel");
    key(&mut prefs, Key::Enter);
    assert!(prefs.app.sheet.is_none() && !prefs.app.submit, "Return cancels a removal");
    key(&mut prefs, Key::Enter);
    key(&mut prefs, Key::Tab);
    assert_eq!(prefs.focused(), "ok", "Remove sits right of Cancel");
    key(&mut prefs, Key::Space);
    assert_eq!(granted(&mut prefs), (Op::RemoveUser, fields(&[b"", b"ua"])));
}

#[test]
fn a_sheet_checks_its_entries_and_builds_the_request_in_wire_order() {
    let mut prefs = users(1000, GROUP_ONE_ADMIN);
    press(&mut prefs, "add-user");
    assert_eq!(entries(&prefs), ["full-name", "login", "new", "confirm", "your-password"]);
    let typed = [("full-name", "New Person"), ("login", "np"), ("new", "longpass1"), ("confirm", "longpass2"), ("your-password", "mine-pw")];
    for (entry, text) in typed {
        type_into(&mut prefs, entry, text);
    }
    key(&mut prefs, Key::Enter);
    assert_eq!(sheet(&prefs).dialog.error(), Some("The passwords do not match"));
    assert!(!prefs.app.submit && secrets_wiped(&prefs));
    assert_eq!(sheet(&prefs).entry("login"), b"np", "text entries are kept");

    type_into(&mut prefs, "new", "short");
    type_into(&mut prefs, "confirm", "short");
    key(&mut prefs, Key::Enter);
    assert_eq!(sheet(&prefs).dialog.error(), Some("Use at least 8 characters"));

    for (entry, text) in [("new", "pässwörd"), ("confirm", "pässwörd"), ("your-password", "mine-pw")] {
        type_into(&mut prefs, entry, text);
    }
    // The tree says how long a secret is, and not what it is.
    let shown = format!("{:?}", prefs.tree());
    assert!(!shown.contains("pässwörd") && !shown.contains("mine-pw"));
    assert_eq!(node(&prefs, "new").value, libjson::json!({"secret": true, "length": 8}));
    go(&mut prefs, "check");
    key(&mut prefs, Key::Space);
    key(&mut prefs, Key::Enter);
    assert!(std::mem::take(&mut prefs.app.submit));
    let run = prefs.app.run().expect("request");
    assert_eq!(run.op, Op::AddUser);
    assert_eq!(run.fields.len(), Op::AddUser.fields());
    assert_eq!(run.fields, [b"mine-pw" as &[u8], b"np", b"New Person", "pässwörd".as_bytes(), b"1"]);

    prefs.app.started();
    assert!(sheet(&prefs).pending() && secrets_wiped(&prefs));
    key(&mut prefs, Key::Escape);
    key(&mut prefs, Key::Enter);
    let ok = middle(&prefs, "ok");
    click(&mut prefs, ok);
    prefs.app.answer(app::OK);
    assert!(prefs.app.sheet.is_some(), "a running change cannot be dismissed");
    assert!(!prefs.app.submit, "or started again");
    prefs.app.finished(Err("Authentication failure".into()));
    assert_eq!(sheet(&prefs).dialog.error(), Some("Authentication failure"));
    assert_eq!(prefs.focused(), "new", "the first secret entry takes the focus");
    prefs.app.finished(Ok(()));
    assert!(prefs.app.sheet.is_none() && prefs.app.reload);
    assert_eq!(prefs.app.status, "Added np");
}

#[test]
fn the_selected_account_goes_to_the_helper_unchanged() {
    let mut prefs = users_at(0, GROUP_ONE_ADMIN, "odd\u{fffd}");
    press(&mut prefs, "admin");
    key(&mut prefs, Key::Enter);
    assert_eq!(granted(&mut prefs), (Op::SetAdmin, fields(&[b"", b"odd\xff", b"1"])));
}

/// DEV-635(2)(a): two logins share your UID. Change Password on the second one's card names
/// that login to the helper, so the helper changes it and not the first login with the UID.
#[test]
fn change_password_names_the_selected_login_when_two_share_your_uid() {
    let passwd = b"root:x:0:0:root:/root:/bin/sh\n\
sam:x:1000:1000:Sam Q:/home/sam:/bin/bsh\n\
samtoo:x:1000:1000:Sam Too:/home/samtoo:/bin/bsh\n";
    let mut app = app_of(1000, Pane::Users, passwd, GROUP_ONE_ADMIN);
    select(&mut app, "samtoo");
    let mut prefs = shown(app);
    press(&mut prefs, "change-password");
    for (entry, text) in [("current", "old-secret"), ("new", "new-secret"), ("confirm", "new-secret")] {
        type_into(&mut prefs, entry, text);
    }
    key(&mut prefs, Key::Enter);
    assert_eq!(granted(&mut prefs), (Op::Password, fields(&[b"old-secret", b"samtoo", b"new-secret"])));
}

/// DEV-635(2)(b): Down and a click arrive in one batch. The click lands on the Change Password
/// button of the frame drawn while your own account was selected; it must not open a sheet
/// over the account now selected, and neither may pressing a button its card does not show.
#[test]
fn a_queued_click_never_acts_on_a_frame_drawn_for_another_selection() {
    let mut prefs = users(1000, GROUP_ONE_ADMIN);
    let at = middle(&prefs, "change-password");
    go(&mut prefs, "users");
    key(&mut prefs, Key::Down);
    assert_eq!(prefs.app.selected_row().map(|r| r.login.as_str()), Some("ua"));
    click(&mut prefs, at);
    assert!(prefs.app.sheet.is_none(), "the click on the earlier frame opened a sheet");
    prefs.app.press(Button::ChangePassword);
    assert!(prefs.app.sheet.is_none(), "Change Password is not on ua's card");
    // Once ua's card is drawn, a click on its button counts.
    redraw(&mut prefs);
    let at = middle(&prefs, "set-password");
    click(&mut prefs, at);
    assert_eq!(sheet(&prefs).login, "ua");
}

/// A sheet's confirm button and its Administrator box act once, on a release over them after a
/// press on them, and not on the press: removing an account deletes its home folder.
#[test]
fn a_sheet_control_acts_only_on_a_release_over_it_after_a_press_on_it() {
    const OFF: (i32, i32) = (10, 10);
    for (opens, control) in [("remove-user", "ok"), ("add-user", "check")] {
        let open = || {
            let mut prefs = users_at(0, GROUP_TWO_ADMINS, "ua");
            press(&mut prefs, opens);
            redraw(&mut prefs);
            prefs
        };
        let acted = |prefs: &Prefs| prefs.app.submit || sheet(prefs).admin() == Some(true);
        let mut prefs = open();
        let on = middle(&prefs, control);
        point(&mut prefs, on, true, false);
        assert!(!acted(&prefs), "{control} acted on the press");
        redraw(&mut prefs);
        point(&mut prefs, OFF, false, true);
        assert!(!acted(&prefs), "{control} acted though the button was released outside");
        point(&mut prefs, OFF, true, false);
        point(&mut prefs, on, false, true);
        assert!(!acted(&prefs), "{control} acted on a press from elsewhere");
        // The sheet closed while the button was down, and the same one opened again.
        point(&mut prefs, on, true, false);
        key(&mut prefs, Key::Escape);
        redraw(&mut prefs);
        press(&mut prefs, opens);
        redraw(&mut prefs);
        point(&mut prefs, on, false, true);
        assert!(!acted(&prefs), "{control} acted on a press meant for an earlier sheet");
        point(&mut prefs, on, true, false);
        redraw(&mut prefs);
        point(&mut prefs, on, false, true);
        assert!(acted(&prefs), "{control} did not act on a click");
        point(&mut prefs, on, false, false);
        assert!(acted(&prefs), "{control} acted twice on one click");
    }
}

/// A window too short even for the buttons cuts them off, and the window manager still reports
/// a release below the window to the window that took the press. A release on the hidden part
/// of Remove is outside the window, so the account and its home folder stay.
#[test]
fn a_release_on_the_part_of_a_button_the_window_cuts_off_does_not_act() {
    let mut prefs = users_at(0, GROUP_TWO_ADMINS, "ua");
    press(&mut prefs, "remove-user");
    // The shortest window that cuts Remove in two.
    let cut = |prefs: &Prefs, h: i32| {
        let [_, y, _, tall] = node(prefs, "ok").bounds.map(|v| v as i32);
        y < h - 2 && h < y + tall - 2
    };
    let edge = (40..WINDOW.1).find(|&h| {
        prefs.layout((WINDOW.0, h));
        cut(&prefs, h)
    });
    let edge = edge.expect("some height cuts the buttons");
    redraw(&mut prefs);
    let x = middle(&prefs, "ok").0;
    point(&mut prefs, (x, edge - 1), true, false);
    point(&mut prefs, (x, edge), false, true);
    assert!(!prefs.app.submit, "a release below the window removed the account");
    point(&mut prefs, (x, edge - 1), false, false);
    assert!(!prefs.app.submit, "the press outlived its release below the window");
    click(&mut prefs, (x, edge - 1));
    assert!(prefs.app.submit, "a click on the visible part of Remove did nothing");
}

/// DEV-635(2)(d): root is outside the listed range. With accounts listed it keeps its own
/// Change Password beside the selected account's Set Password; with an empty list it is offered
/// Change Password, and no button for a card that is not drawn.
#[test]
fn an_unlisted_caller_keeps_change_password_and_undrawn_buttons_stay_out() {
    let mut root = users(0, GROUP_ONE_ADMIN);
    let stops = chain(&mut root);
    assert!(stops.contains(&"change-password".into()) && stops.contains(&"set-password".into()), "{stops:?}");
    press(&mut root, "change-password");
    assert_eq!((sheet(&root).kind, sheet(&root).target.as_slice()), (app::SheetKind::ChangePassword, &b"root"[..]));

    let mut empty = shown(app_of(0, Pane::Users, b"root:x:0:0:root:/root:/bin/sh\n", GROUP_ONE_ADMIN));
    assert_eq!(chain(&mut empty), ["panes", "add-user", "change-password"]);
}

#[test]
fn choosing_a_pane_shows_it_from_its_top_and_a_failed_one_offers_a_retry() {
    let mut prefs = net(1000, vec![iface("eth0")]);
    for pane in PANES {
        let row = middle(&prefs, &format!("panes/{}", pane.key()));
        point(&mut prefs, row, true, false);
        point(&mut prefs, row, false, true);
        redraw(&mut prefs);
        assert_eq!((prefs.app.pane, prefs.focused()), (pane, "panes"));
        // Each reads the live state again (#4585), and choosing the pane shown does not.
        assert!(std::mem::take(&mut prefs.app.reload), "{pane:?}");
        prefs.choose_pane(pane);
        assert!(!prefs.app.reload, "{pane:?}");
        redraw(&mut prefs);
    }
    prefs.app.replace_network(Loaded::Failed("ip: gone".into()));
    prefs.choose_pane(Pane::Network);
    assert_eq!(chain(&mut prefs), ["panes", "retry"]);
    assert_eq!(node(&prefs, "network").value["error"], "ip: gone");
    press(&mut prefs, "retry");
    assert!(prefs.app.reload);
}

fn iface(name: &str) -> network::Iface {
    network::Iface { name: name.into(), up: true, addresses: vec!["10.0.2.15/24".into()], configured: None }
}

fn net(uid: u32, interfaces: Vec<network::Iface>) -> Prefs {
    let mut app = app_of(uid, Pane::Network, PASSWD, GROUP_ONE_ADMIN);
    app.replace_network(Loaded::Ready(network::Network {
        interfaces,
        gateway: Some(("10.0.2.2".into(), "eth0".into())),
        pnp: network::Pnp { dhcp: true, nameservers: vec!["10.0.2.3".into()] },
        client: None,
        nameservers: vec!["10.0.2.3".into()],
        hostname: "breenix".into(),
    }));
    shown(app)
}

#[test]
fn a_standard_user_is_offered_no_network_change() {
    let mut prefs = net(2001, vec![iface("eth0")]);
    for button in NET_BUTTONS {
        let why = prefs.app.net_disabled(button).expect("disabled");
        assert_eq!(why, NetBlock::Refused(Refusal::NotAdmin), "{button:?}");
        assert_eq!(why.message(), "only administrators can change the network settings");
    }
    assert_eq!(chain(&mut prefs), ["panes", "interfaces"]);
}

#[test]
fn without_an_interface_only_dns_and_the_host_name_are_offered() {
    let mut prefs = net(1000, vec![]);
    assert_eq!(prefs.app.net_disabled(Button::UseDhcp), Some(NetBlock::NoInterface));
    assert_eq!(prefs.app.net_disabled(Button::SetStatic), Some(NetBlock::NoInterface));
    assert_eq!(chain(&mut prefs), ["panes", "set-dns", "set-hostname"]);
}

#[test]
fn the_static_sheet_checks_its_values_and_names_the_selected_interface() {
    let mut prefs = net(1000, vec![iface("eth0"), iface("eth1")]);
    go(&mut prefs, "interfaces");
    key(&mut prefs, Key::Down);
    assert_eq!(prefs.app.iface_selected, 1);
    press(&mut prefs, "set-static");
    assert_eq!(entries(&prefs), ["address", "netmask", "gateway", "your-password"]);
    assert_eq!(sheet(&prefs).dialog.title(), "Static Address for eth1");
    // The sheet opens with what the interface has now. The default route is not eth1's.
    let now = |prefs: &Prefs| ["address", "netmask", "gateway"].map(|key| String::from_utf8_lossy(sheet(prefs).entry(key)).into_owned());
    assert_eq!(now(&prefs), ["10.0.2.15", "24", ""]);
    for (entry, text) in [("address", "10.0.2.20"), ("gateway", "10.0.3.2"), ("your-password", "mine-pw")] {
        retype(&mut prefs, entry, text);
    }
    key(&mut prefs, Key::Enter);
    assert_eq!(sheet(&prefs).dialog.error(), Some("The gateway must be on the address's network."));
    assert!(secrets_wiped(&prefs) && !prefs.app.submit);
    assert_eq!(sheet(&prefs).entry("gateway"), b"10.0.3.2", "text entries are kept");
    retype(&mut prefs, "gateway", "10.0.2.2");
    type_into(&mut prefs, "your-password", "mine-pw");
    key(&mut prefs, Key::Enter);
    let wanted = fields(&[b"mine-pw", b"eth1", b"static", b"10.0.2.20", b"24", b"10.0.2.2"]);
    assert_eq!(granted(&mut prefs), (Op::Interface, wanted));
    assert_eq!(prefs.app.status, "eth1 uses a static address");

    // A stanza's values come before the ones in use.
    let mut configured = iface("eth0");
    configured.configured = network::configured(b"iface eth0 inet static\n address 10.0.9.7\n netmask 255.255.0.0\n gateway 10.0.9.1\n", "eth0");
    let mut prefs = net(0, vec![configured]);
    press(&mut prefs, "set-static");
    assert_eq!(now(&prefs), ["10.0.9.7", "255.255.0.0", "10.0.9.1"]);
}

#[test]
fn root_applies_dhcp_dns_and_a_host_name_without_a_password() {
    let mut prefs = net(0, vec![iface("eth0")]);
    press(&mut prefs, "use-dhcp");
    assert!(entries(&prefs).is_empty());
    key(&mut prefs, Key::Enter);
    assert_eq!(granted(&mut prefs), (Op::Interface, fields(&[b"", b"eth0", b"dhcp", b"", b"", b""])));
    assert_eq!(prefs.app.status, "eth0 uses DHCP");

    press(&mut prefs, "set-dns");
    assert_eq!(sheet(&prefs).entry("servers"), b"10.0.2.3");
    retype(&mut prefs, "servers", "192.0.2.53 192.0.2.53");
    key(&mut prefs, Key::Enter);
    assert_eq!(sheet(&prefs).dialog.error(), Some("A name server is listed twice."));
    retype(&mut prefs, "servers", "192.0.2.53 192.0.2.54");
    key(&mut prefs, Key::Enter);
    assert_eq!(granted(&mut prefs), (Op::Dns, fields(&[b"", b"192.0.2.53 192.0.2.54"])));

    press(&mut prefs, "set-hostname");
    assert_eq!(sheet(&prefs).entry("hostname"), b"breenix");
    retype(&mut prefs, "hostname", "new-box");
    key(&mut prefs, Key::Enter);
    assert_eq!(granted(&mut prefs), (Op::Hostname, fields(&[b"", b"new-box"])));
    assert_eq!(prefs.app.status, "Host name set to new-box");
}

fn time(uid: u32, network_time: bool) -> Prefs {
    let mut app = app_of(uid, Pane::DateTime, PASSWD, GROUP_ONE_ADMIN);
    app.replace_datetime(Loaded::Ready(datetime::DateTime {
        clock: "2026-12-22 22:00:00 UTC +0000".into(),
        hours_24: false,
        zone: datetime::Zone::Utc,
        network_time,
        servers: vec!["10.0.2.2".into(), "time.example".into()],
        service: Some(datetime::Service { state: "running".into(), pid: 25, starts: 1 }),
        sync: None,
        now_ms: 0,
    }));
    shown(app)
}

#[test]
fn a_standard_user_is_offered_no_date_or_time_change() {
    let mut prefs = time(2001, false);
    for button in TIME_BUTTONS {
        let why = prefs.app.time_disabled(button).expect("disabled");
        assert_eq!(why, Refusal::NotAdmin, "{button:?}");
        assert_eq!(why.time_message(), "only administrators can change the date and time");
    }
    assert_eq!(chain(&mut prefs), ["panes"]);
}

#[test]
fn a_manual_time_is_offered_only_while_network_time_is_off() {
    let mut on = time(1000, true);
    assert_eq!(on.app.time_disabled(Button::SetTime), Some(Refusal::NetworkTimeOn));
    assert_eq!(chain(&mut on), ["panes", "set-zone", "clock-24-hour", "network-time"]);
    let mut off = time(1000, false);
    assert_eq!(off.app.time_disabled(Button::SetTime), None);
    assert_eq!(chain(&mut off), ["panes", "set-time", "set-zone", "clock-24-hour", "network-time"]);
}

#[test]
fn the_24_hour_switch_asks_the_helper_without_a_sheet() {
    let mut prefs = time(1000, true);
    let shown = |prefs: &Prefs| node(prefs, "datetime").value["shown"].clone();
    assert_eq!(shown(&prefs), "2026-12-22 10:00:00 PM", "12 hours unless it is set");
    go(&mut prefs, "clock-24-hour");
    key(&mut prefs, Key::Space);
    assert!(prefs.app.sheet.is_none() && prefs.app.submit);
    assert_eq!(granted(&mut prefs), (Op::Hours, fields(&[b"", b"24"])));
    assert_eq!((prefs.app.status.as_str(), prefs.app.reload), ("24-hour clock is on", true));

    let Loaded::Ready(d) = &mut prefs.app.datetime else { unreachable!() };
    d.hours_24 = true;
    prefs.refresh();
    assert_eq!(shown(&prefs), "2026-12-22 22:00:00");
    // A change that failed leaves the switch at the setting, and says why.
    key(&mut prefs, Key::Space);
    prefs.app.finished(Err("no space left on device".into()));
    prefs.refresh();
    assert_eq!((prefs.app.switch, prefs.app.status.as_str()), (None, "No space left on device."));
}

#[test]
fn the_light_switch_is_an_administrators_and_asks_for_no_password() {
    let mut prefs = shown(app_of(2001, Pane::Appearance, PASSWD, GROUP_ONE_ADMIN));
    assert_eq!(chain(&mut prefs), ["panes"]);
    let mut prefs = shown(app_of(1000, Pane::Appearance, PASSWD, GROUP_ONE_ADMIN));
    go(&mut prefs, "light-appearance");
    key(&mut prefs, Key::Space);
    assert_eq!(granted(&mut prefs), (Op::Appearance, fields(&[b"", b"light"])));
    assert_eq!((prefs.app.status.as_str(), prefs.app.light), ("The desktop is light", true));
    // The next press is for a dark one again, and one that fails changes nothing.
    prefs.refresh();
    key(&mut prefs, Key::Space);
    assert_eq!(prefs.app.run().map(|run| run.fields.concat()), Some(b"dark".to_vec()));
    prefs.app.finished(Err("no space left on device".into()));
    assert!(prefs.app.light);
}

#[test]
fn network_time_sheets_turn_it_off_or_on_with_the_listed_servers() {
    let mut prefs = time(1000, true);
    press(&mut prefs, "network-time");
    assert_eq!((sheet(&prefs).dialog.title(), sheet(&prefs).kind.key()), ("Turn Off Network Time", "network-time"));
    assert_eq!(entries(&prefs), ["your-password"]);
    type_into(&mut prefs, "your-password", "mine-pw");
    key(&mut prefs, Key::Enter);
    assert_eq!(granted(&mut prefs), (Op::NetworkTime, fields(&[b"mine-pw", b"off", b""])));
    assert_eq!(prefs.app.status, "Network time is off");

    // Turning it on offers the servers the site file lists, to keep or change.
    let mut prefs = time(1000, false);
    press(&mut prefs, "network-time");
    assert_eq!(sheet(&prefs).dialog.title(), "Turn On Network Time");
    assert_eq!(sheet(&prefs).entry("servers"), b"10.0.2.2 time.example");
    type_into(&mut prefs, "servers", " bad_name");
    type_into(&mut prefs, "your-password", "mine-pw");
    key(&mut prefs, Key::Enter);
    assert_eq!(sheet(&prefs).dialog.error(), Some("A time server is a host name or an IPv4 address."));
    assert!(secrets_wiped(&prefs) && !prefs.app.submit, "the password is wiped and nothing runs");
    retype(&mut prefs, "servers", "10.0.2.2 time.example 192.0.2.123");
    type_into(&mut prefs, "your-password", "mine-pw");
    key(&mut prefs, Key::Enter);
    assert_eq!(granted(&mut prefs), (Op::NetworkTime, fields(&[b"mine-pw", b"on", b"10.0.2.2 time.example 192.0.2.123"])));
    assert_eq!(prefs.app.status, "Network time is on");
}

#[test]
fn root_sets_a_zone_and_a_time_without_a_password() {
    let mut prefs = time(0, false);
    press(&mut prefs, "set-zone");
    // With no zone compiled there are the two in `timeconf::RULES`, and the sheet says how to add more.
    assert!(sheet(&prefs).entries[0].options == ["UTC", "America/New_York"] && sheet(&prefs).message.contains("zic"));
    key(&mut prefs, Key::Escape);
    prefs.app.zones = || ["Europe/Paris", "Asia/Kolkata"].map(String::from).to_vec();
    press(&mut prefs, "set-zone");
    assert_eq!(entries(&prefs), ["zone"]);
    assert_eq!(sheet(&prefs).entries[0].options, ["UTC", "America/New_York", "Asia/Kolkata", "Europe/Paris"]);
    assert_eq!(sheet(&prefs).entry("zone"), b"UTC", "the present zone");
    // Down opens the list, and Return picks from it without pressing Apply.
    for k in [Key::Down, Key::Down, Key::Down, Key::Down, Key::Enter] {
        key(&mut prefs, k);
    }
    assert!(sheet(&prefs).entry("zone") == b"Europe/Paris" && !prefs.app.submit);
    key(&mut prefs, Key::Enter);
    assert_eq!(granted(&mut prefs), (Op::Zone, fields(&[b"", b"Europe/Paris"])));
    assert_eq!(prefs.app.status, "Time zone set to Europe/Paris");

    press(&mut prefs, "set-time");
    // The real-time clock keeps its own time, so the sheet says how long a manual time lasts.
    assert!(sheet(&prefs).message.ends_with(app::MANUAL_TIME_LASTS));
    assert_eq!(sheet(&prefs).entry("time"), b"2026-12-22 10:00:00 PM", "the clock as it is");
    retype(&mut prefs, "time", "2031-02-29 07:08");
    key(&mut prefs, Key::Enter);
    assert_eq!(sheet(&prefs).dialog.error(), Some("Enter the date and time as YYYY-MM-DD HH:MM:SS, in the years 2000 to 2099."));
    retype(&mut prefs, "time", "2031-03-01 7:08:09 PM");
    key(&mut prefs, Key::Enter);
    assert_eq!(granted(&mut prefs), (Op::Time, fields(&[b"", b"2031-03-01 7:08:09 PM"])));
    assert_eq!(prefs.app.status, "Date and time set");
}
