//! The desktop session's rules that need no machine: bdm's test-only login switch,
//! the session's environment and process sweep, bsession's autostart list, and
//! whose windows and runtime directory a session's bwm takes.
#[path = "../userspace/programs/src/bdm/environment.rs"]
mod environment;
#[path = "../userspace/programs/src/bdm/sweep.rs"]
mod sweep;
#[path = "../userspace/programs/src/bdm/test_login.rs"]
mod test_login;
#[path = "../userspace/programs/src/bsession/autostart.rs"]
mod autostart;
#[path = "../userspace/programs/src/bwm/viewer.rs"]
mod viewer;
#[path = "../userspace/programs/src/bgreet/protocol.rs"]
mod protocol;
#[path = "../userspace/programs/src/bgreet/bdm_side.rs"]
mod bdm_side;
#[path = "../userspace/programs/src/bgreet/greeter_side.rs"]
mod greeter_side;
#[path = "../userspace/programs/src/bdm/accounts.rs"]
mod accounts;
#[path = "../userspace/programs/src/bgreet/model.rs"]
mod model;

use test_login::{decide, Facts};

const ROOT_0600: Facts = Facts { regular: true, uid: 0, gid: 0, mode: 0o600, links: 1 };
const LIST: Facts = Facts { regular: true, uid: 0, gid: 0, mode: 0o644, links: 1 };
const FIXTURES: &[u8] = b"passwd sshtest:x:1999:1999::/etc/breenix/test-ssh:/bin/bsh\n\
passwd ud:x:2004:2004:Users suite fixture:/etc/breenix/test-users/ud:/bin/bsh\n\
group ud:x:2004:\n\
shadow ua:!:::::::\n\
member wheel uw\n";

#[test]
fn the_switch_names_a_listed_fixture_in_a_suite_boot() {
    assert_eq!(decide(true, &ROOT_0600, b"ud\n", &LIST, FIXTURES), Ok("ud".into()));
    assert_eq!(decide(true, &ROOT_0600, b"ud", &LIST, FIXTURES), Ok("ud".into()));
    let read_only = Facts { mode: 0o400, ..ROOT_0600 };
    assert_eq!(decide(true, &read_only, b"ud\n", &LIST, FIXTURES), Ok("ud".into()));
}

#[test]
fn the_switch_is_ignored_outside_a_suite_boot_whatever_the_file() {
    assert_eq!(decide(false, &ROOT_0600, b"ud\n", &LIST, FIXTURES), Err("not a suite boot"));
}

#[test]
fn the_switch_file_must_be_roots_private_single_regular_file() {
    let cases = [
        (Facts { regular: false, ..ROOT_0600 }, "not a regular file"),
        (Facts { uid: 2004, ..ROOT_0600 }, "not owned by root:root"),
        (Facts { gid: 5, ..ROOT_0600 }, "not owned by root:root"),
        (Facts { mode: 0o640, ..ROOT_0600 }, "mode is not 0600 or stricter"),
        (Facts { mode: 0o604, ..ROOT_0600 }, "mode is not 0600 or stricter"),
        (Facts { mode: 0o700, ..ROOT_0600 }, "mode is not 0600 or stricter"),
        (Facts { mode: 0o4600, ..ROOT_0600 }, "mode is not 0600 or stricter"),
        (Facts { links: 2, ..ROOT_0600 }, "more than one link"),
    ];
    for (facts, why) in cases {
        assert_eq!(decide(true, &facts, b"ud\n", &LIST, FIXTURES), Err(why), "{facts:?}");
    }
}

#[test]
fn only_a_fixture_account_named_alone_is_honoured() {
    for name in [&b"root\n"[..], b"wrb\n", b"ua\n", b"uw\n", b"shadow\n", b"wheel\n", b"u\n"] {
        assert_eq!(decide(true, &ROOT_0600, name, &LIST, FIXTURES), Err("not a test fixture account"), "{name:?}");
    }
    for contents in [&b""[..], b"\n", b"ud\n\n", b"ud\nua\n", b" ud\n", b"ud \n", b"-ud\n", b"u/d\n", b"u\xffd\n",
        b"abcdefghijklmnopqrstuvwxyz0123456\n"] {
        assert_eq!(decide(true, &ROOT_0600, contents, &LIST, FIXTURES), Err("not one account name"), "{contents:?}");
    }
}

#[test]
fn a_fixture_record_others_may_write_names_nobody() {
    for list in [Facts { uid: 2004, ..LIST }, Facts { mode: 0o666, ..LIST }, Facts { mode: 0o664, ..LIST },
        Facts { regular: false, ..LIST }] {
        assert_eq!(decide(true, &ROOT_0600, b"ud\n", &list, FIXTURES), Err("the fixture record is not root's"), "{list:?}");
    }
}

#[test]
fn the_session_environment_is_the_login_environment_and_the_sessions_own() {
    let login = ["HOME=/home/ud", "USER=ud", "LOGNAME=ud", "SHELL=/bin/bsh", "PATH=/usr/bin:/bin:/usr/local/bin"]
        .map(String::from).to_vec();
    assert_eq!(environment::session(login.clone(), "ud", "/run/user/2004", &[]), [
        "HOME=/home/ud", "USER=ud", "LOGNAME=ud", "SHELL=/bin/bsh", "PATH=/usr/bin:/bin:/usr/local/bin",
        "MAIL=/var/mail/ud", "BREENIX_SESSION=desktop", "BREENIX_RUNTIME_DIR=/run/user/2004"]);
    let mut with_mail = login;
    with_mail.push("MAIL=/home/ud/mbox".into());
    let environment = environment::session(with_mail, "ud", "/run/user/2004",
        &[("LANG", "en_US.UTF-8"), ("HOME", "/"), ("TZ", "EST5EDT,M3.2.0,M11.1.0")].map(|(name, value)| (name.into(), value.into())));
    assert_eq!(environment[environment.len() - 2..], ["LANG=en_US.UTF-8", "TZ=EST5EDT,M3.2.0,M11.1.0"], "a system with no zone file");
    assert!(environment.contains(&"HOME=/home/ud".to_string()) && !environment.contains(&"HOME=/".to_string()));
    assert_eq!(environment.iter().filter(|v| v.starts_with("MAIL=")).count(), 1);
    assert!(environment.contains(&"MAIL=/home/ud/mbox".to_string()));
}

#[test]
fn stat_lines_give_pid_and_parent_whatever_the_command_name() {
    assert_eq!(sweep::parse_stat("42 (bwm) S 7 42 42 0 -1 0"), Some((42, 7)));
    assert_eq!(sweep::parse_stat("43 (a b) (c)) R 42 43 42 0"), Some((43, 42)));
    assert_eq!(sweep::parse_stat("44 (x) S"), None);
    assert_eq!(sweep::parse_stat("garbage"), None);
}

#[test]
fn the_session_is_every_descendant_and_nothing_else() {
    // 10 is bdm; 11 the leader; 12 bwm; 13 bterm; 14 its shell; 20 a reparented
    // double fork; 30 an SSH login of the same account, under 1.
    let table = [(1, 0), (10, 1), (14, 13), (11, 10), (12, 11), (13, 11), (20, 10), (21, 20), (30, 1), (31, 30)];
    assert_eq!(sweep::descendants(&table, 10), [14, 11, 12, 13, 20, 21]);
    assert_eq!(sweep::descendants(&table, 30), [31]);
    assert!(sweep::descendants(&table, 99).is_empty());
}

#[test]
fn autostart_lines_are_absolute_commands_and_comments() {
    use autostart::{parse, Line};
    let text = b"# programs\n/usr/bin/bterm\n\n  /usr/bin/bounce  --fast \t2\nbterm\n   # indented comment\n/bin/a\xffb x\n";
    assert_eq!(parse(text), [
        Line::Command(vec![b"/usr/bin/bterm".to_vec()]),
        Line::Command(vec![b"/usr/bin/bounce".to_vec(), b"--fast".to_vec(), b"2".to_vec()]),
        Line::Skipped { line: 5, why: "the program is not an absolute path" },
        Line::Command(vec![b"/bin/a\xffb".to_vec(), b"x".to_vec()]),
    ]);
    assert_eq!(parse(b"/bin/a\0b\n"), [Line::Skipped { line: 1, why: "a word holds a NUL byte" }]);
    assert!(parse(b"").is_empty());
}

#[test]
fn a_session_bwm_shows_its_own_and_roots_windows_only() {
    assert!(viewer::shown(2004, 2004));
    assert!(viewer::shown(2004, 0));
    assert!(!viewer::shown(2004, 2001));
    assert!(!viewer::shown(2004, 101));
    assert!(viewer::shown(0, 2001), "root's bwm shows every window");
}

#[test]
fn bwm_uses_only_its_own_runtime_directory() {
    use viewer::{runtime_plan, Found, Plan};
    assert_eq!(runtime_plan(0, Found::Missing), Plan::Create);
    assert_eq!(runtime_plan(0, Found::Directory { owner: 0 }), Plan::Use);
    assert_eq!(runtime_plan(2004, Found::Directory { owner: 2004 }), Plan::Use);
    assert!(matches!(runtime_plan(2004, Found::Missing), Plan::Refuse(_)));
    assert!(matches!(runtime_plan(2004, Found::Directory { owner: 0 }), Plan::Refuse(_)));
    assert!(matches!(runtime_plan(0, Found::Directory { owner: 2004 }), Plan::Refuse(_)));
    assert!(matches!(runtime_plan(0, Found::Other), Plan::Refuse(_)));
}

// ---- The login screen (M4): the greeter's frames, bdm's rules, and bgreet's model ----

use bdm_side::{encode_reply, parse_request, MAX_REQUEST};
use greeter_side::{encode_request, parse_reply, MAX_REPLY};
use protocol::{frame_at, Listed, Mode, Refusal, Reply, Request};

fn body(frame: &[u8]) -> &[u8] {
    let (range, end) = frame_at(frame, MAX_REPLY).unwrap().unwrap();
    assert_eq!(end, frame.len());
    &frame[range]
}

#[test]
fn greeter_frames_carry_secrets_whole_and_bytes_as_they_are() {
    let secret = b"p\xffss w\0rd";
    let frame = encode_request(&Request::Login { name: b"ud", secret });
    assert_eq!(parse_request(body(&frame)), Ok(Request::Login { name: b"ud", secret }));
    let long = vec![b'x'; protocol::MAX_SECRET];
    let frame = encode_request(&Request::Setup { secret: &long });
    assert!(frame.len() <= 2 + MAX_REQUEST);
    assert_eq!(parse_request(body(&frame)), Ok(Request::Setup { secret: &long }));
    let frame = encode_request(&Request::Renew { secret: b"new one!" });
    assert_eq!(parse_request(body(&frame)), Ok(Request::Renew { secret: b"new one!" }));
    assert_eq!(parse_request(body(&encode_request(&Request::Cancel))), Ok(Request::Cancel));
}

#[test]
fn bdm_refuses_greeter_frames_that_are_long_short_trailing_or_unknown() {
    let over = vec![b'x'; protocol::MAX_SECRET + 1];
    assert!(parse_request(body(&encode_request(&Request::Setup { secret: &over }))).is_err());
    let name = [b'n'; protocol::MAX_NAME + 1];
    assert!(parse_request(body(&encode_request(&Request::Login { name: &name, secret: b"pw" }))).is_err());
    assert!(parse_request(&[1, 2, 0, b'u']).is_err(), "a name field cut short");
    assert!(parse_request(&[2, 1, 0, b'p', b'!']).is_err(), "a byte after the last field");
    assert!(parse_request(&[9]).is_err());
    assert!(parse_request(&[]).is_err());
    // A frame longer than the reader allows is refused before its body arrives.
    let length = (MAX_REQUEST as u16 + 1).to_le_bytes();
    assert!(frame_at(&length, MAX_REQUEST).is_err());
    assert!(frame_at(&[0, 0], MAX_REQUEST).is_err());
    assert_eq!(frame_at(&[3, 0, 2, 1], MAX_REQUEST), Ok(None), "a frame still arriving");
}

#[test]
fn the_first_frame_lists_accounts_and_the_mode() {
    let accounts = vec![
        Listed { login: "owner".into(), full_name: "Ow\u{e9}n".into(), uid: 1000 },
        Listed { login: "ud".into(), full_name: "ud".into(), uid: 2004 },
    ];
    for mode in [Mode::Login, Mode::Setup, Mode::Locked] {
        let hello = Reply::Hello { mode, box_login: "owner".into(), box_name: "Ow\u{e9}n".into(), accounts: accounts.clone() };
        assert_eq!(parse_reply(body(&encode_reply(&hello))), Ok(hello));
    }
    for reply in [Reply::Accepted, Reply::Change, Reply::Refused(Refusal::Incorrect), Reply::Refused(Refusal::Length),
                  Reply::Refused(Refusal::NotSet), Reply::Refused(Refusal::Same)] {
        assert_eq!(parse_reply(body(&encode_reply(&reply))), Ok(reply));
    }
    // A full name past the limit is cut at a character boundary, not mid-character.
    let long = "\u{e9}".repeat(protocol::MAX_FULL_NAME);
    let hello = Reply::Hello { mode: Mode::Login, box_login: String::new(), box_name: String::new(),
        accounts: vec![Listed { login: "a".into(), full_name: long, uid: 1001 }] };
    let Ok(Reply::Hello { accounts, .. }) = parse_reply(body(&encode_reply(&hello))) else { panic!("no hello") };
    assert_eq!(accounts[0].full_name, "\u{e9}".repeat(protocol::MAX_FULL_NAME / 2));
}

#[test]
fn the_login_screen_lists_people_with_login_shells_only() {
    let passwd = b"root:x:0:0:root:/root:/bin/bsh\n\
greeter:x:101:101:Login screen:/nonexistent:/bin/nologin\n\
owner:x:1000:1000:Box Owner,Room 1,,:/home/owner:/bin/bsh\n\
svc:x:1001:1001::/var/svc:/bin/nologin\n\
ua:x:2001:2001::/etc/breenix/test-users/ua:/bin/bsh\n\
twice:x:2002:2002::/h:/bin/bsh\n\
twice:x:2003:2003::/h:/bin/bsh\n\
-dash:x:2005:2005::/h:/bin/bsh\n\
bad\xc3\xa9:x:2006:2006::/h:/bin/bsh\n\
latin:x:2010:2010:Ren\xe9 L:/h:/bin/\xffsh\n\
latin1:x:2011:2011:Ren\xe9 L:/h:/bin/sh\n\
lead:x:02007:2007::/h:/bin/bsh\n\
short:x:2008:2008::/h\n\
nobody:x:65534:65534:nobody:/nonexistent:/bin/bsh\n\
ctl:x:2009:2009:A\x07B:/h:/bin/sh\n";
    let shells = vec![b"/bin/sh".to_vec(), b"/bin/bsh".to_vec(), b"/bin/\xffsh".to_vec()];
    let listed = accounts::listed(passwd, &shells);
    let shown: Vec<(&str, &str, u32)> = listed.iter().map(|a| (a.login.as_str(), a.full_name.as_str(), a.uid)).collect();
    // A comment that is not UTF-8 shows the login name; a shell that is not UTF-8 still matches
    // its line in /etc/shells byte for byte.
    assert_eq!(shown, [("owner", "Box Owner", 1000), ("ua", "ua", 2001), ("latin", "latin", 2010),
        ("latin1", "latin1", 2011), ("ctl", "AB", 2009)]);
}

#[test]
fn only_an_empty_field_or_the_install_lock_brings_the_first_boot_form() {
    assert_eq!(accounts::mode(Some(b"!")), Mode::Setup);
    assert_eq!(accounts::mode(Some(b"")), Mode::Setup);
    assert_eq!(accounts::mode(Some(b"!$6$rounds=500000$salt$hash")), Mode::Locked);
    assert_eq!(accounts::mode(Some(b"!!")), Mode::Locked);
    assert_eq!(accounts::mode(Some(b"*")), Mode::Login);
    assert_eq!(accounts::mode(Some(b"$6$rounds=500000$salt$hash")), Mode::Login);
    assert_eq!(accounts::mode(None), Mode::Login);
}

#[test]
fn a_new_password_has_eight_characters_and_no_nul() {
    assert!(accounts::acceptable(b"eight ch"));
    assert!(!accounts::acceptable(b"seven c"));
    // Characters, not bytes: seven two-byte characters are too few.
    assert!(!accounts::acceptable("\u{e9}".repeat(7).as_bytes()));
    assert!(accounts::acceptable("\u{e9}".repeat(8).as_bytes()));
    assert!(accounts::acceptable(b"\xff\xfe\xfd\xfc\xfb\xfa\xf9\xf8"));
    assert!(!accounts::acceptable(b"eight\0ch"));
    assert!(accounts::acceptable(&[b'x'; protocol::MAX_SECRET]));
    assert!(!accounts::acceptable(&[b'x'; protocol::MAX_SECRET + 1]));
}

#[test]
fn greeter_output_cannot_read_as_bdms() {
    use accounts::Source::{Bgreet, Bwm};
    assert_eq!(accounts::relayed(Bwm, b"[bwm] first frame read back: ok"), b"[bwm] first frame read back: ok");
    assert_eq!(accounts::relayed(Bwm, b"VALUE bwm-check-us 12"), b"VALUE bwm-check-us 12");
    assert_eq!(accounts::relayed(Bgreet, b"[bgreet] login screen shown"), b"[bgreet] login screen shown");
    assert_eq!(accounts::relayed(Bwm, b"[bdm] session owner leader 9"), b"[greeter] [bdm] session owner leader 9");
    assert_eq!(accounts::relayed(Bgreet, b"[init] desktop services started"), b"[greeter] [init] desktop services started");
    assert_eq!(accounts::relayed(Bwm, &[b'x'; 2000]).len(), "[greeter] ".len() + 1024);
}

#[test]
fn neither_greeter_process_writes_as_the_other_or_moves_the_console() {
    use accounts::Source::{Bgreet, Bwm};
    // bgreet cannot write bwm's receipts, and bwm cannot write bgreet's.
    assert_eq!(accounts::relayed(Bgreet, b"[bwm] first frame read back: ok"), b"[greeter] [bwm] first frame read back: ok");
    assert_eq!(accounts::relayed(Bgreet, b"VALUE bwm-check-us 1"), b"[greeter] VALUE bwm-check-us 1");
    assert_eq!(accounts::relayed(Bwm, b"[bgreet] login screen shown"), b"[greeter] [bgreet] login screen shown");
    // A carriage return or an escape sequence arrives as text, so it cannot redraw a line as init's.
    assert_eq!(accounts::relayed(Bwm, b"[bwm] ERROR: \x1b[2J\r[init] x"), b"[bwm] ERROR: \\x1b[2J\\x0d[init] x");
    assert_eq!(accounts::relayed(Bgreet, b"[bgreet] a\tb\x7f"), b"[bgreet] a\tb\\x7f");
    // C1 controls are escaped whether they arrive as a lone byte or as UTF-8, and a
    // backslash is doubled, so a written escape cannot pass for one bdm made.
    assert_eq!(accounts::relayed(Bwm, b"[bwm] \x9b2J \xc2\x9b2J"), b"[bwm] \\x9b2J \\xc2\\x9b2J");
    assert_eq!(accounts::relayed(Bgreet, b"[bgreet] \\x1b"), b"[bgreet] \\\\x1b");
    // Other bytes that are not UTF-8, and printable text outside ASCII, pass unchanged.
    assert_eq!(accounts::relayed(Bwm, b"[bwm] \xff\xfe"), b"[bwm] \xff\xfe");
    assert_eq!(accounts::relayed(Bwm, "[bwm] caf\u{e9} \u{2014}".as_bytes()), "[bwm] caf\u{e9} \u{2014}".as_bytes());
}

fn hello(mode: Mode) -> Reply {
    Reply::Hello { mode, box_login: "owner".into(), box_name: "Owen".into(), accounts: vec![
        Listed { login: "owner".into(), full_name: "Owen".into(), uid: 1000 },
        Listed { login: "ud".into(), full_name: "ud".into(), uid: 2004 },
    ] }
}

fn sent(frame: &[u8]) -> Request<'_> {
    let (range, _) = frame_at(frame, MAX_REQUEST).unwrap().unwrap();
    parse_request(&frame[range]).unwrap()
}

/// The form says beside each field what is wrong with it, keeps what was typed, and does not
/// submit until both entries are right (ruling DEV-657(3)).
#[test]
fn first_boot_says_live_what_each_field_needs_then_sends_one_copy() {
    use model::{Focus, Key, Model, Screen, Tone};
    let mut m = Model::new(hello(Mode::Setup), &[]).unwrap();
    assert_eq!((m.screen, m.focus, m.ready()), (Screen::Setup, Focus::New, false));
    assert_eq!(m.hint(Focus::New), Some((model::RULE, Tone::Quiet)), "the rule shows before any mistake");
    m.text("seven c");
    assert!(m.key(Key::Enter).is_none());
    assert_eq!((m.hint(Focus::New), m.focus), (Some((model::RULE, Tone::Bad)), Focus::New));
    m.text("!");
    assert_eq!(m.hint(Focus::New), Some((model::RULE, Tone::Good)));
    assert!(m.key(Key::Enter).is_none(), "Return moves on to the second field");
    assert_eq!((m.focus, m.hint(Focus::Confirm)), (Focus::Confirm, None));
    m.text("seven");
    assert_eq!(m.hint(Focus::Confirm), None, "right so far is not a mismatch");
    m.text("X");
    assert_eq!(m.hint(Focus::Confirm), Some((model::MISMATCH, Tone::Bad)));
    assert!(!m.order().contains(&Focus::Submit) && m.press(Focus::Submit).is_none() && m.key(Key::Enter).is_none());
    assert_eq!((m.new.chars(), m.confirm.chars(), m.focus), (8, 6, Focus::Confirm), "a mismatch keeps what was typed");
    m.key(Key::Backspace);
    m.text(" c!");
    assert_eq!((m.hint(Focus::Confirm), m.ready()), (Some((model::MATCH, Tone::Good)), true));
    // The account list is not reachable from the first-boot form.
    m.focus_on(Focus::Accounts);
    m.pick();
    assert_eq!((m.screen, m.focus), (Screen::Setup, Focus::Confirm));
    let frame = m.key(Key::Enter).expect("a setup frame");
    assert_eq!(sent(&frame), Request::Setup { secret: b"seven c!" });
    assert_eq!((m.new.bytes().len(), m.confirm.bytes().len(), m.shown(Focus::New)), (0, 0, 8));
    m.text("ignored while bdm answers");
    assert_eq!(m.new.bytes().len(), 0);
    m.reply(Reply::Accepted);
    assert!(m.accepted && !m.pending);
}

/// The box account comes first and is chosen, and the test fixtures' accounts come last,
/// hidden until asked for (ruling DEV-657(4)).
#[test]
fn people_come_first_and_fixtures_stay_behind_their_row() {
    use model::{Focus, Key, Model, Screen};
    let listed = |login: &str, uid| Listed { login: login.into(), full_name: login.into(), uid };
    let with = |accounts| Reply::Hello { mode: Mode::Login, box_login: "owner".into(), box_name: "Owen".into(), accounts };
    let fixtures = model::fixture_names(std::str::from_utf8(FIXTURES).unwrap());
    assert_eq!(fixtures, ["sshtest", "ud"]);
    let mut m = Model::new(with(vec![listed("sshtest", 1999), listed("ud", 2004), listed("kit", 1001), listed("owner", 1000)]), &fixtures).unwrap();
    let order: Vec<&str> = m.accounts.iter().map(|a| a.login.as_str()).collect();
    assert_eq!((order, m.people, m.selected), (vec!["owner", "kit", "sshtest", "ud"], 2, 0));
    assert_eq!((m.screen, m.focus, m.expanded), (Screen::People, Focus::Accounts, false));
    m.press(Focus::Others);
    assert!(m.expanded);
    m.choose(3);
    m.press(Focus::Others);
    assert_eq!((m.expanded, m.selected), (false, 1), "a hidden account is not left chosen");
    // The wheel stays among the rows shown; Down goes on to the hidden ones and shows them.
    m.choose_from(9);
    assert_eq!((m.expanded, m.selected), (false, 1));
    m.key(Key::Down);
    assert_eq!((m.expanded, m.selected), (true, 2));
    m.key(Key::Up);
    assert_eq!(m.selected, 1);
    // Typing goes to the chosen person's password.
    m.text("s");
    assert_eq!((m.screen, m.focus, m.password.chars()), (Screen::Password, Focus::Password, 1));
    m.key(Key::Escape);
    assert_eq!((m.screen, m.password.chars()), (Screen::Password, 0));
    m.key(Key::Escape);
    assert_eq!(m.screen, Screen::People);
    // A password may start with a space, and Show does not outlast the entry it was pressed for.
    m.text(" s");
    m.press(Focus::Reveal);
    assert_eq!((m.password.bytes(), m.reveal), (&b" s"[..], true));
    m.key(Key::Up);
    assert_eq!((m.selected, m.password.chars(), m.reveal), (0, 0, false));
    m.text("s");
    m.press(Focus::Reveal);
    m.key(Key::Escape);
    assert_eq!((m.password.chars(), m.reveal), (0, false));
    // One person is not asked to choose, and an image with fixtures alone lists them.
    let one = Model::new(with(vec![listed("ud", 2004), listed("owner", 1000)]), &fixtures).unwrap();
    assert_eq!((one.screen, one.focus, one.selected), (Screen::Password, Focus::Password, 0));
    let bare = Model::new(with(vec![listed("sshtest", 1999), listed("ud", 2004)]), &fixtures).unwrap();
    assert_eq!((bare.screen, bare.people, bare.has_others()), (Screen::People, 2, false));
}

#[test]
fn login_sends_the_chosen_account_and_shows_one_message_for_a_refusal() {
    use model::{Focus, Key, Model, Screen};
    let mut m = Model::new(hello(Mode::Login), &[]).unwrap();
    assert_eq!((m.screen, m.focus, m.selected), (Screen::People, Focus::Accounts, 0));
    assert!(m.key(Key::Enter).is_none());
    assert_eq!((m.screen, m.focus), (Screen::Password, Focus::Password), "a person's password field has the keyboard");
    m.text("typed for owner");
    m.key(Key::Down);
    assert_eq!((m.selected, m.password.bytes().len()), (1, 0), "choosing another account wipes the password");
    m.key(Key::Down);
    assert_eq!(m.selected, 1);
    m.text("ud's secret");
    let frame = m.key(Key::Enter).expect("a login frame");
    assert_eq!(sent(&frame), Request::Login { name: b"ud", secret: b"ud's secret" });
    assert_eq!(m.password.bytes().len(), 0);
    assert!(m.key(Key::Enter).is_none(), "nothing more is sent while bdm answers");
    m.reply(Reply::Refused(Refusal::Incorrect));
    assert_eq!((m.message, m.focus, m.pending), (Some(model::INCORRECT), Focus::Password, false));
    assert_eq!((m.screen, m.account().unwrap().login.as_str()), (Screen::Password, "ud"), "a refusal keeps the person");
    // An empty password makes no frame.
    assert!(m.key(Key::Enter).is_none());
    // An aged-out password asks for a new one; Escape leaves that form.
    m.text("old secret");
    m.key(Key::Enter).expect("a login frame");
    m.reply(Reply::Change);
    assert_eq!((m.screen, m.focus), (Screen::Renew, Focus::New));
    m.text("new secret");
    m.key(Key::Tab);
    m.text("new secret");
    let frame = m.key(Key::Enter).expect("a renew frame");
    assert_eq!(sent(&frame), Request::Renew { secret: b"new secret" });
    m.reply(Reply::Refused(Refusal::Same));
    assert_eq!(m.message, Some(model::SAME));
    let frame = m.key(Key::Escape).expect("a cancel frame");
    assert_eq!(sent(&frame), Request::Cancel);
    assert_eq!((m.screen, m.focus), (Screen::Password, Focus::Password));
}

#[test]
fn a_locked_box_account_shows_a_notice_and_no_form() {
    let m = model::Model::new(hello(Mode::Locked), &[]).unwrap();
    assert_eq!(m.screen, model::Screen::People);
    assert_eq!(m.notice.as_deref(), Some("The account owner is locked"));
    assert!(model::Model::new(Reply::Accepted, &[]).is_none());
}

#[test]
fn the_first_boot_form_names_the_box_account_and_edits_whole_characters() {
    use model::{Focus, Key, Model};
    let mut m = Model::new(hello(Mode::Setup), &[]).unwrap();
    assert_eq!((m.box_login.as_str(), m.box_name.as_str()), ("owner", "Owen"));
    assert_eq!(m.accounts.iter().find(|a| a.uid == accounts::BOX_UID).map(|a| a.login.as_str()), Some("owner"));
    m.key(Key::BackTab);
    assert_eq!(m.focus, Focus::Reveal, "the button is no stop until it can be pressed");
    m.key(Key::BackTab);
    assert_eq!((m.focus, m.focus.key()), (Focus::Confirm, "confirm"));
    m.text("ab\u{e9}");
    m.key(Key::Backspace);
    assert_eq!(m.confirm.bytes(), b"ab", "Backspace removes the whole two-byte character");
    m.wipe();
    assert_eq!((m.password.bytes().len(), m.new.bytes().len(), m.confirm.bytes().len()), (0, 0, 0));
}
