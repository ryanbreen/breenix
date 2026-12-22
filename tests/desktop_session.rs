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
    assert_eq!(environment::session(login.clone(), "ud", 2004), [
        "HOME=/home/ud", "USER=ud", "LOGNAME=ud", "SHELL=/bin/bsh", "PATH=/usr/bin:/bin:/usr/local/bin",
        "MAIL=/var/mail/ud", "BREENIX_SESSION=desktop", "BREENIX_RUNTIME_DIR=/run/user/2004"]);
    let mut with_mail = login;
    with_mail.push("MAIL=/home/ud/mbox".into());
    let environment = environment::session(with_mail, "ud", 2004);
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
