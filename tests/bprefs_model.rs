//! Preferences' model: the About parsers, the Users rows, which buttons each
//! caller is offered, and how a sheet validates and builds the helper request.
// The modules are the app's own; the drawing, the tree, and the live reads
// that use the rest of them are in bprefs.rs, which this test does not build.
#![allow(dead_code)]
#[path = "../userspace/programs/src/bprefs/about.rs"]
mod about;
#[path = "../userspace/programs/src/bprefs/app.rs"]
mod app;
#[path = "../userspace/programs/src/bprefs/datetime.rs"]
mod datetime;
#[path = "../userspace/programs/src/bprefs/hits.rs"]
mod hits;
#[path = "../userspace/programs/src/bprefs/layout.rs"]
mod layout;
#[path = "../userspace/programs/src/bprefs_helper/netconf.rs"]
mod netconf;
#[path = "../userspace/programs/src/bprefs/network.rs"]
mod network;
#[path = "../userspace/programs/src/network_time.rs"]
mod network_time;
#[path = "../userspace/programs/src/bprefs_helper/rules.rs"]
mod rules;
#[path = "../userspace/programs/src/secret_field.rs"]
mod secret_field;
#[path = "../userspace/programs/src/bprefs/secret_dialog.rs"]
mod secret_dialog;
#[path = "../userspace/programs/src/bprefs_helper/timeconf.rs"]
mod timeconf;
#[path = "../userspace/programs/src/bprefs_helper/wire.rs"]
mod wire;

use app::{App, Button, Focus, Key, Loaded, NetBlock, Pane, Users, NET_BUTTONS, PANES, TIME_BUTTONS};
use hits::{Hit, Hits, Target};
use layout::Frame;
use libbui::Theme;
use rules::Refusal;
use wire::Op;

const PASSWD: &[u8] = b"root:x:0:0:root:/root:/bin/sh\n\
sam:x:1000:1000:Sam Q,Room 2:/home/sam:/bin/bsh\n\
ua:x:2001:2001::/home/ua:/bin/bsh\n\
odd\xff:x:2002:2002::/home/odd:/bin/bsh\n\
daemon:x:2:2::/:/bin/false\n";
const GROUP_ONE_ADMIN: &[u8] = b"root:x:0:\nwheel:x:10:sam\n";
const GROUP_TWO_ADMINS: &[u8] = b"root:x:0:\nwheel:x:10:sam,ua\n";

fn app(uid: u32, group: &[u8]) -> App {
    let users = Loaded::Ready(Users::new(uid, PASSWD.to_vec(), group.to_vec()));
    let mut app = App::new(uid, Pane::Users, Loaded::Failed("not read".into()), users);
    app.settle_focus();
    app
}

/// A window with room for the areas the click tests make up.
const CLIENT: [i32; 2] = [760, 560];

fn select(app: &mut App, login: &str) {
    app.selected = match &app.users {
        Loaded::Ready(users) => users.rows.iter().position(|r| r.login == login).expect("listed"),
        Loaded::Failed(e) => panic!("{e}"),
    };
}

#[test]
fn about_reads_the_memory_total_and_processors_exactly() {
    let meminfo = "MemTotal:        2015232 kB\nMemFree:  10 kB\n";
    assert_eq!(about::memory_total_kb(meminfo), Some(2_015_232));
    assert_eq!(about::memory_total_kb("MemTotal: 12 MB\n"), None);
    assert_eq!(about::memory_total_kb("MemFree: 1 kB\n"), None);
    assert_eq!(about::processor_count("processor\t: 0\nmodel: x\n\nprocessor\t: 1\n"), 2);
    assert_eq!(about::first_line("Breenix version 1\nmore\n"), "Breenix version 1");
    let release = about::kernel_release("Breenix version 0.1.0 (kernel) (rustc nightly) #1 commit=407c1b722fadfa714");
    assert_eq!(release.version.as_deref(), Some("0.1.0"));
    assert_eq!(release.build.as_deref(), Some("407c1b722fad"));
    assert_eq!(release.toolchain.as_deref(), Some("rustc nightly"));
    assert_eq!(about::kernel_release("Linux-ish line"), about::Release::default());
}

#[test]
fn users_lists_user_accounts_with_their_raw_names() {
    let app = app(1000, GROUP_ONE_ADMIN);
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
    let mut app = app(2001, GROUP_TWO_ADMINS);
    assert_eq!(app.selected_row().map(|r| r.login.as_str()), Some("ua"));
    assert_eq!(app.password_button(), Button::ChangePassword);
    assert!(!app.shown(Button::SetPassword));
    select(&mut app, "sam");
    assert_eq!(app.password_button(), Button::SetPassword);
    let chain = app.chain();
    assert!(chain.contains(&Focus::Button(Button::SetPassword)));
    assert!(!chain.contains(&Focus::Button(Button::ChangePassword)));
    // root is not listed: the selection starts on the first account.
    assert_eq!(self::app(0, GROUP_ONE_ADMIN).selected, 0);
}

/// In the window as it opens, the About, Users, and Network cards, buttons, and captions sit
/// inside the content column and above the status line under the three looks, and the column
/// does not need to scroll; the account list shows at least one row and at most one per account.
#[test]
fn the_panes_fit_the_window_under_the_three_looks() {
    // The layout has to fit under the three looks, the product's included.
    let looks = [("current", Theme::current()), ("fixture", Theme::fixture()), ("alt", Theme::alt())]; // look-guard:ok: the three looks must fit
    for (name, t) in looks {
        let f = Frame::new(layout::WINDOW, 0);
        let (left, width) = layout::column(&t, f);
        let floor = layout::floor(&t, f);
        let inside = |a: layout::Area, what: &str| {
            assert!(a[0] >= left && a[0] + a[2] <= left + width, "{name}: {what} {a:?} leaves the column");
            assert!(a[1] >= layout::content_top(&t, f) && layout::bottom(a) <= floor, "{name}: {what} {a:?} passes {floor}");
        };
        let about = layout::about(&t, f, 6, 2);
        inside(about.hero, "hero");
        inside(about.hardware, "hardware");
        let rows = match about.software {
            Some((caption, software)) => {
                assert!(caption[1] >= layout::bottom(about.hardware), "{name}: software caption overlaps");
                inside(software, "software");
                about.hardware[3] / t.group.row_height + software[3] / t.group.row_height
            }
            None => about.hardware[3] / t.group.row_height,
        };
        assert_eq!(rows, 8, "{name}: a row went missing");
        for accounts in [0, 1, 3, 40] {
            for me in [false, true] {
                let users = layout::users(&t, f, accounts, me);
                assert!(users.visible >= 1 && users.visible <= accounts.max(1), "{name}: {} rows for {accounts}", users.visible);
                let areas = [("list", users.list), ("add", users.add), ("remove", users.remove), ("reason", users.reason), ("detail", users.detail)];
                for (what, a) in areas.into_iter().chain(users.me.map(|a| ("me", a))) {
                    inside(a, what);
                }
                assert!(users.add[1] >= layout::bottom(users.list) && users.detail[1] >= layout::bottom(users.add), "{name}: users cards overlap");
                assert!(users.remove[0] >= users.add[0] + users.add[2] && users.reason[0] >= users.remove[0] + users.remove[2], "{name}: buttons overlap");
                assert_eq!(users.me.is_some(), me);
            }
        }
        let network = layout::network(&t, f, 5);
        for (what, a) in [("interfaces", network.interfaces), ("actions", network.actions), ("settings", network.settings)] {
            inside(a, what);
        }
        let datetime = layout::datetime(&t, f);
        for (what, a) in [("clock", datetime.clock), ("network time", datetime.network), ("time hint", datetime.hint)] {
            inside(a, what);
        }
        assert!(datetime.network_caption[1] >= layout::bottom(datetime.clock) && datetime.hint[1] >= layout::bottom(datetime.network), "{name}: date and time cards overlap");
        let last = layout::pane_row(&t, PANES.len() - 1);
        assert!(last[0] + last[2] <= layout::sidebar(&t, f)[2] && layout::bottom(last) <= layout::WINDOW[1], "{name}: pane list");
    }
}

/// Tab through `app`'s controls, and through each selection of its list, settling the scroll
/// before each as a frame does: the focused control's top and bottom are between `lo` and `hi`.
fn each_control_in_sight(t: &Theme, size: [i32; 2], app: &mut App, (lo, hi): (i32, i32), what: &str) {
    for focus in app.chain() {
        app.focus = focus;
        let rows = match (focus, &app.users, &app.network) {
            (Focus::Users, Loaded::Ready(u), _) => u.rows.len(),
            (Focus::Interfaces, _, Loaded::Ready(n)) => n.interfaces.len(),
            _ => 1,
        };
        for row in 0..rows {
            match focus {
                Focus::Users => app.selected = row,
                Focus::Interfaces => app.iface_selected = row,
                _ => {}
            }
            layout::settle_scroll(t, size, app);
            if focus == Focus::Panes {
                continue;
            }
            let band = layout::focus_band(t, Frame::new(size, app.scroll), app);
            let (top, bottom) = band.unwrap_or_else(|| panic!("{what}: {focus:?} has no place"));
            assert!(top >= lo && bottom <= hi, "{what}: {focus:?} (row {row}) at {top}..{bottom} is outside {lo}..{hi}");
        }
    }
}

/// Ruling DEV-635(2)(c): a client 600 pixels high at 2x is 300 logical units. Under the three
/// looks, at the opening width and a narrower one, each control Tab reaches in the Users pane
/// (as an administrator and as root), the Network pane, the Date & Time pane, and the Add User sheet has its top
/// and bottom in sight when it has the focus: the layout follows the client, and the column
/// or the sheet scrolls to the focus.
#[test]
fn every_control_is_in_sight_when_focused_in_a_short_window() {
    let looks = [("current", Theme::current()), ("fixture", Theme::fixture()), ("alt", Theme::alt())]; // look-guard:ok: every look must reach every control
    let accounts: String = (0..8).map(|i| format!("u{i}:x:{}:{}::/home/u{i}:/bin/bsh\n", 1000 + i, 1000 + i)).collect();
    let passwd = format!("root:x:0:0:root:/root:/bin/sh\n{accounts}").into_bytes();
    let group = b"root:x:0:\nwheel:x:10:u0\n".to_vec();
    let users_app = |uid: u32| {
        let mut app = App::new(uid, Pane::Users, Loaded::Failed("not read".into()), Loaded::Ready(Users::new(uid, passwd.clone(), group.clone())));
        app.settle_focus();
        app
    };
    for (name, t) in looks {
        for width in [760, 600] {
            let size = [width, 300];
            let floor = layout::floor(&t, Frame::new(size, 0));
            for uid in [1000, 0] {
                for start in [0, 7] {
                    let mut app = users_app(uid);
                    app.selected = start;
                    each_control_in_sight(&t, size, &mut app, (0, floor), &format!("{name} {width} users as {uid}"));
                }
            }
            let mut net = net_app(0, ["eth0", "eth1", "eth2", "eth3"].map(iface).to_vec());
            each_control_in_sight(&t, size, &mut net, (0, floor), &format!("{name} {width} network"));
            for (uid, on) in [(0, false), (1000, true)] {
                let mut time = time_app(uid, on);
                each_control_in_sight(&t, size, &mut time, (0, floor), &format!("{name} {width} date and time as {uid}"));
            }
            let mut sheet = users_app(1000);
            sheet.activate(Focus::Button(Button::AddUser));
            assert_eq!(sheet.sheet.as_ref().map(|s| (s.fields.len(), s.admin.is_some())), Some((5, true)));
            each_control_in_sight(&t, size, &mut sheet, (0, size[1]), &format!("{name} {width} add-user sheet"));
        }
    }
}

#[test]
fn a_standard_user_is_offered_only_their_own_password() {
    let mut app = app(2001, GROUP_ONE_ADMIN);
    assert_eq!(app.disabled(Button::ChangePassword), None);
    for button in [Button::AddUser, Button::SetPassword, Button::Admin, Button::Remove] {
        assert_eq!(app.disabled(button), Some(Refusal::NotAdmin), "{button:?}");
    }
    let chain = app.chain();
    assert_eq!(chain, [Focus::Panes, Focus::Users, Focus::Button(Button::ChangePassword)]);
    app.focus = Focus::Button(Button::Remove);
    app.key(Key::Enter);
    assert!(app.sheet.is_none(), "a disabled button opens nothing");
}

#[test]
fn the_last_administrator_and_yourself_are_protected() {
    let mut app = app(1000, GROUP_ONE_ADMIN);
    select(&mut app, "sam");
    assert_eq!(app.disabled(Button::Remove), Some(Refusal::Yourself));
    assert_eq!(app.disabled(Button::Admin), Some(Refusal::LastAdmin));
    assert_eq!(app.disabled(Button::SetPassword), None);
    select(&mut app, "ua");
    assert_eq!(app.disabled(Button::Remove), None);
    assert_eq!(app.disabled(Button::Admin), None);

    let mut app = self::app(0, GROUP_ONE_ADMIN);
    select(&mut app, "sam");
    assert_eq!(app.disabled(Button::Remove), Some(Refusal::LastAdmin));
    let mut app = self::app(0, GROUP_TWO_ADMINS);
    select(&mut app, "sam");
    assert_eq!(app.disabled(Button::Remove), None);
    assert_eq!(app.disabled(Button::Admin), None);
}

#[test]
fn root_is_an_administrator_without_a_password_field() {
    let mut app = app(0, GROUP_ONE_ADMIN);
    select(&mut app, "ua");
    app.focus = Focus::Button(Button::Remove);
    app.key(Key::Enter);
    let sheet = app.sheet.as_ref().expect("sheet");
    assert!(sheet.fields.is_empty());
    // Removing is destructive: Cancel is its default button, so Return presses Cancel.
    assert_eq!(app.focus, Focus::Cancel);
    app.key(Key::Enter);
    assert!(app.sheet.is_none() && !app.submit, "Return cancels a removal");
    app.focus = Focus::Button(Button::Remove);
    app.key(Key::Enter);
    app.key(Key::Tab);
    assert_eq!(app.focus, Focus::Ok, "Remove sits right of Cancel");
    app.key(Key::Space);
    assert!(app.submit);
    let run = app.run().expect("request");
    assert_eq!(run.op, Op::RemoveUser);
    assert_eq!(run.fields, [b"" as &[u8], b"ua"]);
}

#[test]
fn a_sheet_checks_its_entries_and_builds_the_request_in_wire_order() {
    let mut app = app(1000, GROUP_ONE_ADMIN);
    app.focus = Focus::Button(Button::AddUser);
    app.key(Key::Enter);
    let keys: Vec<&str> = app.sheet.as_ref().unwrap().fields.iter().map(|f| f.key).collect();
    assert_eq!(keys, ["full-name", "login", "new", "confirm", "your-password"]);
    let type_into = |app: &mut App, i: usize, text: &str| {
        app.focus = Focus::Field(i);
        app.text(text);
    };
    type_into(&mut app, 0, "New Person");
    type_into(&mut app, 1, "np");
    type_into(&mut app, 2, "longpass1");
    type_into(&mut app, 3, "longpass2");
    type_into(&mut app, 4, "mine-pw");
    app.key(Key::Enter);
    let sheet = app.sheet.as_ref().unwrap();
    assert_eq!(sheet.error.as_deref(), Some("The passwords do not match"));
    assert!(!app.submit);
    assert!(sheet.fields.iter().filter(|f| f.is_secret()).all(|f| f.bytes().is_empty()), "secrets are wiped");
    assert_eq!(sheet.fields[1].bytes(), b"np", "text fields are kept");

    type_into(&mut app, 2, "short");
    type_into(&mut app, 3, "short");
    app.key(Key::Enter);
    assert_eq!(app.sheet.as_ref().unwrap().error.as_deref(), Some("Use at least 8 characters"));

    type_into(&mut app, 2, "pässwörd");
    type_into(&mut app, 3, "pässwörd");
    type_into(&mut app, 4, "mine-pw");
    app.focus = Focus::Check;
    app.key(Key::Space);
    app.key(Key::Enter);
    assert!(app.submit);
    let run = app.run().expect("request");
    assert_eq!(run.op, Op::AddUser);
    assert_eq!(run.fields.len(), Op::AddUser.fields());
    assert_eq!(run.fields, [b"mine-pw" as &[u8], b"np", b"New Person", "pässwörd".as_bytes(), b"1"]);

    app.started();
    assert!(app.sheet.as_ref().unwrap().pending);
    assert!(app.sheet.as_ref().unwrap().fields.iter().filter(|f| f.is_secret()).all(|f| f.bytes().is_empty()));
    app.key(Key::Escape);
    assert!(app.sheet.is_some(), "a running change cannot be dismissed");
    app.finished(Err("Authentication failure".into()));
    let sheet = app.sheet.as_ref().unwrap();
    assert_eq!(sheet.error.as_deref(), Some("Authentication failure"));
    assert_eq!(app.focus, Focus::Field(2), "the first secret field takes the focus");
    app.finished(Ok(()));
    assert!(app.sheet.is_none() && app.reload);
    assert_eq!(app.status, "Added np");
}

#[test]
fn the_selected_account_goes_to_the_helper_unchanged() {
    let mut app = app(0, GROUP_ONE_ADMIN);
    select(&mut app, "odd\u{fffd}");
    app.focus = Focus::Button(Button::Admin);
    app.key(Key::Enter);
    app.key(Key::Enter);
    let run = app.run().expect("request");
    assert_eq!(run.op, Op::SetAdmin);
    assert_eq!(run.fields, [b"" as &[u8], b"odd\xff", b"1"]);
}

/// DEV-635(2)(a): two logins share your UID. Change Password on the second one's card names
/// that login to the helper, so the helper changes it and not the first login with the UID.
#[test]
fn change_password_names_the_selected_login_when_two_share_your_uid() {
    let passwd = b"root:x:0:0:root:/root:/bin/sh\n\
sam:x:1000:1000:Sam Q:/home/sam:/bin/bsh\n\
samtoo:x:1000:1000:Sam Too:/home/samtoo:/bin/bsh\n";
    let users = Loaded::Ready(Users::new(1000, passwd.to_vec(), GROUP_ONE_ADMIN.to_vec()));
    let mut app = App::new(1000, Pane::Users, Loaded::Failed("not read".into()), users);
    select(&mut app, "samtoo");
    app.activate(Focus::Button(Button::ChangePassword));
    for text in ["old-secret", "new-secret", "new-secret"] {
        app.text(text);
        app.key(Key::Tab);
    }
    app.activate(Focus::Ok);
    let run = app.run().expect("request");
    assert_eq!(run.op, Op::Password);
    assert_eq!(run.fields, [b"old-secret" as &[u8], b"samtoo", b"new-secret"]);
}

/// DEV-635(2)(b): Down and a click arrive in one batch. The click lands on the Change Password
/// button of the frame drawn while your own account was selected; it must not open a sheet
/// over the account now selected, and neither may pressing a button its card does not show.
#[test]
fn a_queued_click_never_acts_on_a_frame_drawn_for_another_selection() {
    let mut app = app(1000, GROUP_ONE_ADMIN);
    assert_eq!(app.selected_row().map(|r| r.login.as_str()), Some("sam"));
    app.focus = Focus::Users;
    let drawn = vec![Hit { target: Target::Control(Focus::Button(Button::ChangePassword)), rect: [400, 300, 120, 24] }];
    let mut hits = Hits::default();
    hits.redrawn(drawn, CLIENT, &app);
    app.key(Key::Down);
    assert_eq!(app.selected_row().map(|r| r.login.as_str()), Some("ua"));
    hits.button(&mut app, true, 410, 310);
    hits.button(&mut app, false, 410, 310);
    assert!(app.sheet.is_none(), "the click on the earlier frame opened {:?}", app.sheet.as_ref().map(|s| s.kind));
    app.activate(Focus::Button(Button::ChangePassword));
    assert!(app.sheet.is_none(), "Change Password is not on ua's card");
}

/// A sheet's confirm button and its Administrator box act once, on a release over them after a
/// press on them, and not on the press: removing an account deletes its home folder.
#[test]
fn a_sheet_control_acts_only_on_a_release_over_it_after_a_press_on_it() {
    const ON: (i32, i32) = (410, 310);
    const OFF: (i32, i32) = (10, 10);
    for (opens, control) in [(Button::Remove, Focus::Ok), (Button::AddUser, Focus::Check)] {
        let open = || {
            let mut app = app(0, GROUP_TWO_ADMINS);
            select(&mut app, "ua");
            app.activate(Focus::Button(opens));
            assert!(app.sheet.is_some(), "{opens:?} opens its sheet");
            app
        };
        let drawn = || vec![Hit { target: Target::Control(control), rect: [400, 300, 120, 24] }];
        let acted = |app: &App| app.submit || app.sheet.as_ref().is_some_and(|s| s.admin == Some(true));
        let send = |hits: &mut Hits, app: &mut App, pressed, (x, y): (i32, i32)| hits.button(app, pressed, x, y);

        // Released outside, with a frame drawn while the button is down.
        let mut app = open();
        let mut hits = Hits::default();
        hits.redrawn(drawn(), CLIENT, &app);
        send(&mut hits, &mut app, true, ON);
        assert!(!acted(&app), "{control:?} acted on the press");
        hits.redrawn(drawn(), CLIENT, &app);
        send(&mut hits, &mut app, false, OFF);
        assert!(!acted(&app), "{control:?} acted though the button was released outside");
        // Pressed elsewhere and released on it.
        send(&mut hits, &mut app, true, OFF);
        send(&mut hits, &mut app, false, ON);
        assert!(!acted(&app), "{control:?} acted on a press from elsewhere");
        // The pointer was taken away while the button was down.
        send(&mut hits, &mut app, true, ON);
        hits.cancel();
        send(&mut hits, &mut app, false, ON);
        assert!(!acted(&app), "{control:?} acted after the press was cancelled");
        // Another view was drawn while the button was down, then the same sheet again.
        send(&mut hits, &mut app, true, ON);
        app.key(Key::Escape);
        hits.redrawn(Vec::new(), CLIENT, &app);
        let mut app = open();
        hits.redrawn(drawn(), CLIENT, &app);
        send(&mut hits, &mut app, false, ON);
        assert!(!acted(&app), "{control:?} acted on a press meant for an earlier sheet");

        // A press and a release on it, with a frame drawn between them, act once.
        send(&mut hits, &mut app, true, ON);
        hits.redrawn(drawn(), CLIENT, &app);
        send(&mut hits, &mut app, false, ON);
        assert!(acted(&app), "{control:?} did not act on a click");
        send(&mut hits, &mut app, false, ON);
        assert!(acted(&app), "{control:?} acted twice on one click");
    }
}

/// A short window cuts off the lower part of the Remove User sheet's buttons, and the window
/// manager still reports a release below the window to the window that took the press. A release
/// on the hidden part of Remove is outside the window, so the account and its home folder stay.
#[test]
fn a_release_on_the_part_of_a_button_the_window_cuts_off_does_not_act() {
    const SHORT: [i32; 2] = [760, 156];
    let t = Theme::active();
    let mut app = app(1000, GROUP_TWO_ADMINS);
    select(&mut app, "ua");
    app.activate(Focus::Button(Button::Remove));
    app.text("mine-pw");
    layout::settle_scroll(t, SHORT, &mut app);
    let sheet = app.sheet.as_ref().expect("the Remove User sheet");
    let top = layout::sheet_of(t, Frame::new(SHORT, 0), sheet, sheet.scroll).buttons;
    let (edge, bottom) = (SHORT[1], top + t.control_height);
    assert!(top < edge && edge < bottom, "the window cuts Remove, at {top}..{bottom}, in two");
    let drawn = || vec![Hit { target: Target::Control(Focus::Ok), rect: [600, top, 80, t.control_height] }];

    let mut hits = Hits::default();
    hits.redrawn(drawn(), SHORT, &app);
    hits.button(&mut app, true, 640, edge - 1);
    hits.button(&mut app, false, 640, edge);
    assert!(!app.submit, "a release below the window removed the account");
    // That release ended the press, so a later one on the visible part is ignored.
    hits.button(&mut app, false, 640, edge - 1);
    assert!(!app.submit, "the press outlived its release below the window");
    // The visible part still takes a click.
    hits.button(&mut app, true, 640, edge - 1);
    hits.button(&mut app, false, 640, edge - 1);
    assert!(app.submit, "a click on the visible part of Remove did nothing");
}

/// While the helper runs, its sheet's confirm button is drawn disabled: a second click must not
/// start the helper again.
#[test]
fn a_click_while_the_helper_runs_does_not_submit_again() {
    let mut app = app(0, GROUP_TWO_ADMINS);
    select(&mut app, "ua");
    app.activate(Focus::Button(Button::Remove));
    app.activate(Focus::Ok);
    assert!(std::mem::take(&mut app.submit), "the first click submits");
    app.started();
    app.activate(Focus::Ok);
    assert!(!app.submit, "the second click submitted again");
}

/// DEV-635(2)(d): root is outside the listed range. With accounts listed it keeps its own
/// Change Password beside the selected account's Set Password; with an empty list it is offered
/// Change Password, and no button for a card that is not drawn.
#[test]
fn an_unlisted_caller_keeps_change_password_and_undrawn_buttons_stay_out() {
    let mut root = app(0, GROUP_ONE_ADMIN);
    assert!(root.shown(Button::ChangePassword) && root.shown(Button::SetPassword));
    assert!(root.chain().contains(&Focus::Button(Button::ChangePassword)));
    root.activate(Focus::Button(Button::ChangePassword));
    assert_eq!(root.sheet.as_ref().map(|s| (s.kind, s.target.clone())), Some((app::SheetKind::ChangePassword, b"root".to_vec())));

    let only_root = Users::new(0, b"root:x:0:0:root:/root:/bin/sh\n".to_vec(), GROUP_ONE_ADMIN.to_vec());
    let mut empty = App::new(0, Pane::Users, Loaded::Failed("not read".into()), Loaded::Ready(only_root));
    empty.settle_focus();
    for b in [Button::SetPassword, Button::Admin] {
        assert!(!empty.shown(b) && !empty.chain().contains(&Focus::Button(b)), "{b:?} has no card to sit on");
    }
    assert!(empty.shown(Button::ChangePassword));
    assert_eq!(empty.chain(), [Focus::Panes, Focus::Users, Focus::Button(Button::AddUser), Focus::Button(Button::ChangePassword)]);
}

#[test]
fn secret_fields_edit_by_character_and_show_dots() {
    let mut field = secret_dialog::Field::secret("new", "New password");
    field.push_str("aé\u{7}b");
    assert_eq!(field.bytes(), "aéb".as_bytes(), "control characters are dropped");
    assert_eq!(field.shown(), "\u{2022}\u{2022}\u{2022}");
    field.pop();
    field.pop();
    assert_eq!(field.bytes(), b"a");
    field.push_str(&"x".repeat(wire::MAX_SECRET + 5));
    assert_eq!(field.bytes(), b"a", "a paste past the limit is refused whole");
    field.clear_secret();
    assert!(field.bytes().is_empty());
}

/// Typing goes at a field's end, so text too wide for the field shows its end, at the look's
/// size and at the largest the user can choose; shorter text starts at the field's left.
#[test]
fn a_field_shows_the_end_of_text_too_wide_for_it() {
    use libgfx::ttf_font::{text_width_bytes, CachedFont, Font};
    let sans = include_bytes!("../fonts/DejaVuSans.ttf");
    let mut font = CachedFont::with_default_cache(Font::parse(sans).unwrap());
    let t = Theme::active();
    let (left, right) = (2 * t.space.m, 2 * (t.field_width - t.space.m));
    let dns = secret_dialog::Field::text("servers", "Name servers", 64);
    let secret = secret_dialog::Field::secret("new", "New password");
    for (field, fits) in [
        (dns.filled("192.168.100.1"), true),
        (secret_dialog::Field::text("servers", "Name servers", 64).filled("192.168.100.1 192.168.100.2 192.168.100.3"), false),
        (secret.filled(&"x".repeat(64)), false),
    ] {
        for size in [1.0, 1.25] {
            let width = text_width_bytes(&mut font, field.shown().as_bytes(), 2.0 * size * t.text.body);
            assert_eq!(width <= right - left, fits, "{} is {width} wide", field.shown());
            let x = layout::field_text_x(left, right, width);
            assert_eq!((x == left, x + width <= right), (fits, true), "{} at {x}, {width} wide, in {left}..{right}", field.shown());
        }
    }
}

fn iface(name: &str) -> network::Iface {
    network::Iface { name: name.into(), up: true, addresses: vec!["10.0.2.15/24".into()], configured: None }
}

fn net_app(uid: u32, interfaces: Vec<network::Iface>) -> App {
    let mut app = app(uid, GROUP_ONE_ADMIN);
    app.choose_pane(Pane::Network);
    let net = network::Network {
        interfaces,
        gateway: Some(("10.0.2.2".into(), "eth0".into())),
        pnp: network::Pnp { dhcp: true, nameservers: vec!["10.0.2.3".into()] },
        client: None,
        nameservers: vec!["10.0.2.3".into()],
        hostname: "breenix".into(),
    };
    app.replace_network(Loaded::Ready(net));
    app
}

#[test]
fn a_standard_user_is_offered_no_network_change() {
    let app = net_app(2001, vec![iface("eth0")]);
    for button in NET_BUTTONS {
        let why = app.net_disabled(button).expect("disabled");
        assert_eq!(why, NetBlock::Refused(Refusal::NotAdmin), "{button:?}");
        assert_eq!(why.message(), "only administrators can change the network settings");
    }
    assert_eq!(app.chain(), [Focus::Panes, Focus::Interfaces]);
}

#[test]
fn without_an_interface_only_dns_and_the_host_name_are_offered() {
    let app = net_app(1000, vec![]);
    assert_eq!(app.net_disabled(Button::UseDhcp), Some(NetBlock::NoInterface));
    assert_eq!(app.net_disabled(Button::SetStatic), Some(NetBlock::NoInterface));
    assert_eq!(app.chain(), [Focus::Panes, Focus::Button(Button::SetDns), Focus::Button(Button::SetHostname)]);
    let failed = {
        let mut app = net_app(1000, vec![]);
        app.replace_network(Loaded::Failed("ip: gone".into()));
        app
    };
    assert_eq!(failed.chain(), [Focus::Panes, Focus::Retry]);
}

#[test]
fn the_static_sheet_checks_its_values_and_names_the_selected_interface() {
    let mut app = net_app(1000, vec![iface("eth0"), iface("eth1")]);
    app.focus = Focus::Interfaces;
    app.key(Key::Down);
    assert_eq!(app.iface_selected, 1);
    app.focus = Focus::Button(Button::SetStatic);
    app.key(Key::Enter);
    let keys: Vec<&str> = app.sheet.as_ref().unwrap().fields.iter().map(|f| f.key).collect();
    assert_eq!(keys, ["address", "netmask", "gateway", "your-password"]);
    assert_eq!(app.sheet.as_ref().unwrap().title, "Static Address for eth1");
    let type_into = |app: &mut App, i: usize, text: &str| {
        app.focus = Focus::Field(i);
        app.text(text);
    };
    type_into(&mut app, 0, "10.0.2.20");
    type_into(&mut app, 1, "24");
    type_into(&mut app, 2, "10.0.3.2");
    type_into(&mut app, 3, "mine-pw");
    app.key(Key::Enter);
    let sheet = app.sheet.as_ref().unwrap();
    assert_eq!(sheet.error.as_deref(), Some("The gateway must be on the address's network."));
    assert!(sheet.fields[3].bytes().is_empty(), "the password is wiped");
    assert!(!app.submit);

    assert_eq!(sheet.fields[2].bytes(), b"10.0.3.2", "text fields are kept");
    app.focus = Focus::Field(2);
    for _ in 0.."10.0.3.2".len() {
        app.key(Key::Backspace);
    }
    type_into(&mut app, 2, "10.0.2.2");
    type_into(&mut app, 3, "mine-pw");
    app.key(Key::Enter);
    assert!(app.submit, "{:?}", app.sheet.as_ref().unwrap().error);
    let run = app.run().expect("request");
    assert_eq!(run.op, Op::Interface);
    assert_eq!(run.fields, [b"mine-pw" as &[u8], b"eth1", b"static", b"10.0.2.20", b"24", b"10.0.2.2"]);
    app.started();
    app.finished(Ok(()));
    assert_eq!(app.status, "eth1 uses a static address");
}

#[test]
fn root_applies_dhcp_dns_and_a_host_name_without_a_password() {
    let mut app = net_app(0, vec![iface("eth0")]);
    app.focus = Focus::Button(Button::UseDhcp);
    app.key(Key::Enter);
    assert!(app.sheet.as_ref().unwrap().fields.is_empty());
    app.key(Key::Enter);
    let run = app.run().expect("request");
    assert_eq!((run.op, run.fields), (Op::Interface, vec![b"" as &[u8], b"eth0", b"dhcp", b"", b"", b""]));
    app.started();
    app.finished(Ok(()));
    assert_eq!(app.status, "eth0 uses DHCP");

    app.focus = Focus::Button(Button::SetDns);
    app.key(Key::Enter);
    app.focus = Focus::Field(0);
    app.text("192.0.2.53 192.0.2.53");
    app.key(Key::Enter);
    assert_eq!(app.sheet.as_ref().unwrap().error.as_deref(), Some("A name server is listed twice."));
    app.focus = Focus::Field(0);
    for _ in 0.."192.0.2.53".len() {
        app.key(Key::Backspace);
    }
    app.text("192.0.2.54");
    app.key(Key::Enter);
    let run = app.run().expect("request");
    assert_eq!((run.op, run.fields), (Op::Dns, vec![b"" as &[u8], b"192.0.2.53 192.0.2.54"]));
    app.started();
    app.finished(Ok(()));

    app.focus = Focus::Button(Button::SetHostname);
    app.key(Key::Enter);
    app.focus = Focus::Field(0);
    app.text("new-box");
    app.key(Key::Enter);
    let run = app.run().expect("request");
    assert_eq!((run.op, run.fields), (Op::Hostname, vec![b"" as &[u8], b"new-box"]));
    app.started();
    app.finished(Ok(()));
    assert_eq!(app.status, "Host name set to new-box");
}

fn time_app(uid: u32, network_time: bool) -> App {
    let mut app = app(uid, GROUP_ONE_ADMIN);
    app.choose_pane(Pane::DateTime);
    let dt = datetime::DateTime {
        clock: "2026-12-22 10:00:00 UTC +0000".into(),
        zone: datetime::Zone::Utc,
        network_time,
        servers: vec!["10.0.2.2".into(), "time.example".into()],
        service: Some(datetime::Service { state: "running".into(), pid: 25, starts: 1 }),
        sync: None,
        now_ms: 0,
    };
    app.replace_datetime(Loaded::Ready(dt));
    app
}

#[test]
fn a_standard_user_is_offered_no_date_or_time_change() {
    let app = time_app(2001, false);
    for button in TIME_BUTTONS {
        let why = app.time_disabled(button).expect("disabled");
        assert_eq!(why, Refusal::NotAdmin, "{button:?}");
        assert_eq!(why.time_message(), "only administrators can change the date and time");
    }
    assert_eq!(app.chain(), [Focus::Panes]);
}

#[test]
fn a_manual_time_is_offered_only_while_network_time_is_off() {
    let on = time_app(1000, true);
    assert_eq!(on.time_disabled(Button::SetTime), Some(Refusal::NetworkTimeOn));
    assert_eq!(on.chain(), [Focus::Panes, Focus::Button(Button::SetZone), Focus::Button(Button::NetworkTime)]);
    let off = time_app(1000, false);
    assert_eq!(off.time_disabled(Button::SetTime), None);
    assert_eq!(off.chain(), [Focus::Panes, Focus::Button(Button::SetZone), Focus::Button(Button::NetworkTime), Focus::Button(Button::SetTime)]);
    let mut failed = time_app(1000, false);
    failed.replace_datetime(Loaded::Failed("/bin/date: gone".into()));
    assert_eq!(failed.chain(), [Focus::Panes, Focus::Retry]);
}

#[test]
fn network_time_sheets_turn_it_off_or_on_with_the_listed_servers() {
    let mut app = time_app(1000, true);
    app.focus = Focus::Button(Button::NetworkTime);
    app.key(Key::Enter);
    let sheet = app.sheet.as_ref().unwrap();
    assert_eq!((sheet.title.as_str(), sheet.kind.key()), ("Turn Off Network Time", "network-time"));
    assert_eq!(sheet.fields.iter().map(|f| f.key).collect::<Vec<_>>(), ["your-password"]);
    app.focus = Focus::Field(0);
    app.text("mine-pw");
    app.key(Key::Enter);
    let run = app.run().expect("request");
    assert_eq!((run.op, run.fields), (Op::NetworkTime, vec![b"mine-pw" as &[u8], b"off", b""]));
    app.started();
    app.finished(Ok(()));
    assert_eq!(app.status, "Network time is off");

    // Turning it on offers the servers the site file lists, to keep or change.
    let mut app = time_app(1000, false);
    app.focus = Focus::Button(Button::NetworkTime);
    app.key(Key::Enter);
    let sheet = app.sheet.as_ref().unwrap();
    assert_eq!(sheet.title, "Turn On Network Time");
    assert_eq!(sheet.fields[0].bytes(), b"10.0.2.2 time.example");
    app.focus = Focus::Field(0);
    app.text(" bad_name");
    app.focus = Focus::Field(1);
    app.text("mine-pw");
    app.key(Key::Enter);
    let sheet = app.sheet.as_ref().unwrap();
    assert_eq!(sheet.error.as_deref(), Some("A time server is a host name or an IPv4 address."));
    assert!(sheet.fields[1].bytes().is_empty() && !app.submit, "the password is wiped and nothing runs");
    app.focus = Focus::Field(0);
    for _ in 0.." bad_name".len() {
        app.key(Key::Backspace);
    }
    app.text(" 192.0.2.123");
    app.focus = Focus::Field(1);
    app.text("mine-pw");
    app.key(Key::Enter);
    let run = app.run().expect("request");
    assert_eq!((run.op, run.fields), (Op::NetworkTime, vec![b"mine-pw" as &[u8], b"on", b"10.0.2.2 time.example 192.0.2.123"]));
    app.started();
    app.finished(Ok(()));
    assert_eq!(app.status, "Network time is on");
}

#[test]
fn root_sets_a_zone_and_a_time_without_a_password() {
    let mut app = time_app(0, false);
    app.focus = Focus::Button(Button::SetZone);
    app.key(Key::Enter);
    assert_eq!(app.sheet.as_ref().unwrap().fields.iter().map(|f| f.key).collect::<Vec<_>>(), ["zone"]);
    app.focus = Focus::Field(0);
    app.text("../etc/shadow");
    app.key(Key::Enter);
    assert_eq!(app.sheet.as_ref().unwrap().error.as_deref(), Some("A time zone is a name under /usr/share/zoneinfo, such as Europe/Paris, or UTC."));
    app.focus = Focus::Field(0);
    for _ in 0.."../etc/shadow".len() {
        app.key(Key::Backspace);
    }
    app.text("Europe/Paris");
    app.key(Key::Enter);
    let run = app.run().expect("request");
    assert_eq!((run.op, run.fields), (Op::Zone, vec![b"" as &[u8], b"Europe/Paris"]));
    app.started();
    app.finished(Ok(()));
    assert_eq!(app.status, "Time zone set to Europe/Paris");

    app.focus = Focus::Button(Button::SetTime);
    app.key(Key::Enter);
    // The real-time clock keeps its own time, so the sheet says how long a manual time lasts.
    assert!(app.sheet.as_ref().unwrap().message.ends_with(app::MANUAL_TIME_LASTS));
    app.focus = Focus::Field(0);
    app.text("2031-02-29 07:08");
    app.key(Key::Enter);
    assert_eq!(app.sheet.as_ref().unwrap().error.as_deref(), Some("Enter the date and time as YYYY-MM-DD HH:MM:SS, in the years 2000 to 2099."));
    app.focus = Focus::Field(0);
    for _ in 0.."2031-02-29 07:08".len() {
        app.key(Key::Backspace);
    }
    app.text("2031-03-01 07:08:09");
    app.key(Key::Enter);
    let run = app.run().expect("request");
    assert_eq!((run.op, run.fields), (Op::Time, vec![b"" as &[u8], b"2031-03-01 07:08:09"]));
    app.started();
    app.finished(Ok(()));
    assert_eq!(app.status, "Date and time set");
}
