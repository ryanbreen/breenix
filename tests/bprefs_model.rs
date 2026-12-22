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
#[path = "../userspace/programs/src/bprefs_helper/netconf.rs"]
mod netconf;
#[path = "../userspace/programs/src/bprefs/network.rs"]
mod network;
#[path = "../userspace/programs/src/network_time.rs"]
mod network_time;
#[path = "../userspace/programs/src/bprefs_helper/rules.rs"]
mod rules;
#[path = "../userspace/programs/src/bprefs/secret_dialog.rs"]
mod secret_dialog;
#[path = "../userspace/programs/src/bprefs_helper/timeconf.rs"]
mod timeconf;
#[path = "../userspace/programs/src/bprefs_helper/wire.rs"]
mod wire;

use app::{App, Button, Focus, Key, Loaded, NetBlock, Pane, Users, NET_BUTTONS, TIME_BUTTONS};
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

/// Ruling DEV-627(2)(b): once two rows would show the same name, each row whose name is not its
/// login carries the login; a list without a repeated name shows each name alone.
#[test]
fn accounts_sharing_a_name_show_their_logins_on_every_row() {
    let distinct = Users::new(0, PASSWD.to_vec(), Vec::new());
    assert_eq!(distinct.shown(), [("Sam Q", None), ("ua", None), ("odd\u{fffd}", None)]);
    let passwd = b"fa:x:2001:2001:Suite fixture:/home/fa:/bin/bsh\n\
fb:x:2002:2002:Suite fixture:/home/fb:/bin/bsh\n\
sam:x:2003:2003::/home/sam:/bin/bsh\n\
st:x:2004:2004:st:/home/st:/bin/bsh\n\
ann:x:2005:2005:Ann B:/home/ann:/bin/bsh\n";
    let shared = Users::new(0, passwd.to_vec(), Vec::new());
    assert_eq!(
        shared.shown(),
        [("Suite fixture", Some("fa")), ("Suite fixture", Some("fb")), ("sam", None), ("st", None), ("Ann B", Some("ann"))]
    );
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
    assert_eq!(app.focus, Focus::Ok);
    app.key(Key::Enter);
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
