use super::*;

#[test]
fn passwd_default_cost() {
    let secret = Secret(b"new\xffpassword".to_vec());
    let field = passwords::confirmed(&secret, &secret).unwrap();
    assert!(field.starts_with(b"$6$rounds=500000$"));
}

#[test]
fn chpasswd_default_cost() {
    let mut db = password_db();
    let args = Args(bu_opt::Parsed {
        options: vec![],
        operands: vec![],
    });
    passwords::batch_from(&mut db, &args, &b"ann:new\xffpassword\n"[..]).unwrap();
    assert!(db.passwords[0][1].starts_with(b"$6$rounds=500000$"));
}

fn password_db() -> Db {
    Db {
        users: decode(b"ann:x:1:10::/:/bin/sh\n", "passwd").unwrap(),
        passwords: decode(b"ann:!:0::::::\n", "shadow").unwrap(),
        groups: decode(b"staff:x:10:\n", "group").unwrap(),
        secrets: None,
    }
}

#[test]
fn renewal_default_cost() {
    let mut db = password_db();
    let old = Secret(b"old password".to_vec());
    let new = Secret(b"new\xffpassword".to_vec());
    db.passwords[0][1] = passwords::hash(&old.0, 100_000).unwrap();
    renew_row(&mut db, "ann", &old, &new).unwrap();
    assert!(db.passwords[0][1].starts_with(b"$6$rounds=500000$"));
    passwords::verify(&db.passwords[0][1], &new).unwrap();
}

#[test]
fn a_first_password_fills_only_an_install_lock_or_an_empty_field() {
    let new = Secret(b"first\xffpassword".to_vec());
    for field in [&b"!"[..], b""] {
        let mut db = password_db();
        db.passwords[0][1] = field.to_vec();
        db.passwords[0][2] = b"1".to_vec();
        first_row(&mut db, "ann", &new).unwrap();
        assert!(db.passwords[0][1].starts_with(b"$6$rounds=500000$"));
        passwords::verify(&db.passwords[0][1], &new).unwrap();
        assert_eq!(db.passwords[0][2], ac::today().to_string().into_bytes());
    }
    // A hash, an administrator's lock in front of one, `*`, and any other lock stay as they are.
    let set = passwords::hash(b"old password", 1000).unwrap();
    let locked = [&b"!"[..], &set].concat();
    for field in [set, locked, b"*".to_vec(), b"!!".to_vec(), b"!*".to_vec()] {
        let mut db = password_db();
        db.passwords[0][1] = field.clone();
        assert!(first_row(&mut db, "ann", &new).is_err());
        assert_eq!(db.passwords[0][1], field);
    }
    let mut db = password_db();
    assert!(first_row(&mut db, "ann", &Secret(b"seven c".to_vec())).is_err());
    assert_eq!(db.passwords[0][1], b"!");
    assert!(first_row(&mut db, "bob", &new).is_err());
}

#[test]
fn a_group_admin_cannot_delegate_or_change_another_login() {
    let mut db = Db {
        users: decode(
            b"ann:x:1001:10::/:/bin/sh\nbob:x:1002:10::/:/bin/sh\n",
            "passwd",
        )
        .unwrap(),
        passwords: decode(b"ann:!:1::::::\nbob:!:1::::::\n", "shadow").unwrap(),
        groups: decode(b"staff:x:10:\n", "group").unwrap(),
        secrets: Some(decode(b"staff:!:ann:\n", "gshadow").unwrap()),
    };
    let add = Args(bu_opt::Parsed {
        options: vec![bu_opt::OptionValue {
            name: "add",
            value: Some(OsStr::new("bob")),
        }],
        operands: vec![],
    });
    assert!(groups::manage(&mut db, &add, 1002, b"staff").is_err());
    groups::manage(&mut db, &add, 1001, b"staff").unwrap();
    assert_eq!(db.groups[0][3], b"bob");
    let delegate = Args(bu_opt::Parsed {
        options: vec![bu_opt::OptionValue {
            name: "administrators",
            value: Some(OsStr::new("bob")),
        }],
        operands: vec![OsStr::new("bob")],
    });
    assert!(groups::manage(&mut db, &delegate, 1001, b"staff").is_err());
    assert!(target(&db, &delegate, 1001).is_err());
    let lock = Args(bu_opt::Parsed {
        options: vec![bu_opt::OptionValue {
            name: "delete",
            value: None,
        }],
        operands: vec![],
    });
    assert!(passwords::change(&mut db, &lock, 1001, b"ann").is_err());
    assert_eq!(db.passwords[0][1], b"!");
}

const STEP: &str = "BU_SHADOW_KILL_STEP";
const ROOT: &str = "BU_SHADOW_KILL_ROOT";
const USERS: &[u8] = b"ann:x:1:10::/:/bin/sh\nbob:x:2:10::/:/bin/sh\ncat:x:3:10::/:/bin/sh\n";
/// The reader accepts a last record without its newline, and an undone edit
/// must not add one.
const TABLES: [(&str, u32, &[u8]); 4] = [
    ("passwd", 0o644, USERS),
    (
        "shadow",
        0o600,
        b"ann:!:1::::::\nbob:!:1::::::\ncat:!:1::::::",
    ),
    ("group", 0o644, b"staff:x:10:\nteam:x:11:\nwheel:x:12:"),
    ("gshadow", 0o600, b"staff:!::\nteam:!::\nwheel:!::"),
];

fn edited(old: &Db, group: bool) -> Db {
    let mut db = old.clone();
    if group {
        db.groups = decode(b"staff:x:10:\nnext:x:11:\nnew:x:13:\n", "group").unwrap();
        db.secrets = Some(decode(b"staff:!::\nnext:!::\nnew:!::\n", "gshadow").unwrap());
    } else {
        let rows = b"ann:x:1:10::/:/bin/sh\nnext:x:2:10::/:/bin/sh\nnew:x:4:10::/:/bin/sh\n";
        db.users = decode(rows, "passwd").unwrap();
        db.passwords = decode(b"ann:!:1::::::\nnext:!:1::::::\nnew:!:1::::::\n", "shadow").unwrap();
    }
    db
}

/// One vigr session adds bob to wheel in both files. The new gshadow starts with
/// the bytes of the old one, whose last record has no final newline.
fn joined(old: &Db) -> Db {
    let mut db = old.clone();
    db.groups[2][3] = b"bob".to_vec();
    db.secrets.as_mut().unwrap()[2][3] = b"bob".to_vec();
    db
}

/// The writer that `publish_and_die` starts. A normal run passes without it.
#[test]
fn a_writer_that_kills_itself() {
    let (Some(root), Ok(plan)) = (std::env::var_os(ROOT), std::env::var(STEP)) else {
        return;
    };
    let (pair, stop) = plan.split_once(' ').unwrap();
    let (root, stop) = (PathBuf::from(root), stop.parse::<usize>().unwrap());
    let old = snapshot(&root).unwrap();
    let new = match pair {
        "joined" => joined(&old),
        _ => edited(&old, pair == "group"),
    };
    let mut at = 0;
    let mut step = |_: &'static str| {
        if at == stop {
            bu_sys::signal::kill(std::process::id() as i32, 9).unwrap();
            // The test runner has two threads, and this one must not go on.
            loop {
                std::thread::park()
            }
        }
        at += 1;
        Ok(())
    };
    guarded(&root, &old, |_| {
        publish_at(&root, &old, &new, &mut step)?;
        step("end").map_err(ioerr)
    })
    .unwrap()
}

/// Publish an edit that adds, deletes, and renames entries, from a process
/// that kills itself at one step. True means that it finished before that.
fn publish_and_die(root: &Path, group: bool, stop: usize) -> bool {
    use std::{os::unix::process::ExitStatusExt, process::Command};
    let pair = if group { "group" } else { "passwd" };
    // The cleaner holds the output pipe until it has finished.
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "commands::tests::a_writer_that_kills_itself"])
        .env(ROOT, root)
        .env(STEP, format!("{pair} {stop}"))
        .output()
        .unwrap();
    assert!(
        child.status.success() || child.status.signal() == Some(9),
        "{pair}, step {stop}: {child:?}"
    );
    child.status.success()
}

fn tree(label: &str, gshadow: bool) -> PathBuf {
    let root = std::env::current_dir()
        .unwrap()
        .join(format!("test-{label}-{}", std::process::id()));
    let etc = root.join("etc");
    let mode = |n| std::os::unix::fs::PermissionsExt::from_mode(n);
    fs::create_dir_all(&etc).unwrap();
    fs::set_permissions(&etc, mode(0o755)).unwrap();
    for (name, bits, data) in TABLES {
        if gshadow || name != "gshadow" {
            fs::write(etc.join(name), data).unwrap();
            fs::set_permissions(etc.join(name), mode(bits)).unwrap();
        }
    }
    root
}

fn names(root: &Path) -> Vec<String> {
    fs::read_dir(root.join("etc"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name != ".pwd.lock" && !TABLES.iter().any(|t| t.0 == name))
        .collect()
}

fn original(root: &Path) -> bool {
    TABLES
        .iter()
        .all(|(name, _, data)| fs::read(root.join("etc").join(name)).unwrap() == *data)
}

/// The cleaner of a killed writer leaves both files old or both new.
#[test]
fn a_killed_publication_leaves_a_whole_pair() {
    for pair in ["passwd", "group", "first gshadow"] {
        let mut outcomes = Vec::new();
        for stop in 0.. {
            let root = tree("killed", pair != "first gshadow");
            let mut old = Db::load(&root).unwrap();
            let group = pair != "passwd";
            let new = edited(&old, group);
            let finished = publish_and_die(&root, group, stop);
            let now = Db::load(&root).unwrap();
            if now.secrets.is_some() {
                groups::protected(&mut old);
            }
            assert!(now == old || now == new, "{pair}, step {stop}");
            assert!(
                now == new || pair == "first gshadow" || original(&root),
                "{pair}, step {stop}: other bytes"
            );
            now.validate_edit().unwrap();
            assert!(names(&root).is_empty(), "{pair}, step {stop}");
            outcomes.push(now == new);
            fs::remove_dir_all(&root).unwrap();
            if finished {
                break;
            }
        }
        // Each rename and sync is a step. Only the rename that ends the commit
        // keeps the edit: the step after it, the end, and a run without a kill.
        assert!(outcomes.len() > 20, "{pair}: {outcomes:?}");
        assert!(outcomes.is_sorted(), "{pair}: {outcomes:?}");
        assert_eq!(
            outcomes.iter().filter(|new| **new).count(),
            3,
            "{pair}: {outcomes:?}"
        );
    }
}

/// A directory in place of a staged file makes the cleaner fail. The next
/// account command then starts from the original files.
#[test]
fn a_failed_rollback_is_left_to_the_next_writer() {
    for (group, blocked) in [(true, "passwd+"), (false, "gshadow+")] {
        let mut mixed = 0;
        for stop in 0.. {
            let root = tree("blocked", true);
            let blocked = root.join("etc").join(blocked);
            fs::create_dir(&blocked).unwrap();
            let finished = publish_and_die(&root, group, stop);
            let private = names(&root)
                .into_iter()
                .find(|name| name.starts_with(".account-edit-"));
            let old = Db::load(&root).unwrap();
            if !original(&root) && old != edited(&old, group) {
                mixed += 1;
                let private = root.join("etc").join(private.expect("no recovery state"));
                for (name, _, data) in TABLES {
                    let saved = fs::read(private.join(format!("original-{name}"))).unwrap();
                    assert_eq!(saved, data, "step {stop}, {name}");
                }
                fs::remove_dir(&blocked).unwrap();
                if stop % 2 == 0 {
                    snapshot(&root).unwrap();
                } else {
                    let a = Args(bu_opt::Parsed {
                        options: vec![],
                        operands: vec![],
                    });
                    // Not a valid name, so that only the undo changes a file.
                    crate::run("chage", &a, &root, b"-", false).unwrap_err();
                }
                assert!(original(&root), "step {stop}");
                assert!(names(&root).is_empty(), "step {stop}");
            }
            fs::remove_dir_all(&root).unwrap();
            if finished {
                break;
            }
        }
        assert!(mixed > 2, "{mixed}");
    }
}

const COMMAND: &str = "BU_SHADOW_COMMAND";

/// The whole command that `command` starts. A normal run passes without it.
#[test]
fn a_command_in_its_own_process() {
    let (Some(root), Ok(line)) = (std::env::var_os(ROOT), std::env::var(COMMAND)) else {
        return;
    };
    let mut words = line.split(' ').map(OsString::from);
    let tool = words.next().unwrap().into_string().unwrap();
    let mut argv = vec!["-R".into(), root];
    argv.extend(words);
    crate::execute(&tool, "0.0.0", &argv).unwrap()
}

/// Run an account command, with an editor that leaves the file as it is.
fn attempt(root: &Path, line: &str) -> std::process::Output {
    std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "commands::tests::a_command_in_its_own_process"])
        .env(ROOT, root)
        .env(COMMAND, line)
        .env("VISUAL", "true")
        .output()
        .unwrap()
}

/// Run an account command with SOURCE_DATE_EPOCH at day 2 and `input` on stdin.
fn pinned(root: &Path, line: &str, input: &[u8]) -> std::process::Output {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "commands::tests::a_command_in_its_own_process"])
        .env(ROOT, root)
        .env(COMMAND, line)
        .env("SOURCE_DATE_EPOCH", "172800")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

/// SOURCE_DATE_EPOCH pins the change day only for a real user ID of 0, so a
/// caller who is not root cannot move the aging of a password with it.
#[test]
fn only_root_pins_the_change_day() {
    let real = bu_sys::user_ids().0;
    let root = tree("pinned", false);
    for (line, input) in [
        ("chpasswd -s 1000", &b"ann:password1\n"[..]),
        ("passwd -l ann", b""),
        ("passwd -u ann", b""),
        ("passwd -d bob", b""),
    ] {
        let before = ac::today();
        let done = pinned(&root, line, input);
        let after = ac::today();
        assert!(done.status.success(), "{line}: {done:?}");
        let user = if line.starts_with("chpasswd") {
            "ann"
        } else {
            &line[10..]
        };
        let shadow = fs::read(root.join("etc/shadow")).unwrap();
        let row = shadow
            .split(|b| *b == b'\n')
            .find(|r| r.starts_with(format!("{user}:").as_bytes()))
            .unwrap();
        let day = parse::id(row.split(|b| *b == b':').nth(2).unwrap()).unwrap();
        if real == 0 {
            assert_eq!(day, 2, "{line}");
        } else {
            assert!(day == before || day == after, "{line}: day {day}");
        }
    }
    fs::remove_dir_all(&root).unwrap();
}

fn command(root: &Path, line: &str) {
    let done = attempt(root, line);
    assert!(done.status.success(), "{line}: {done:?}");
}

/// Kill a publication at each step, with a cleaner that cannot undo it. `then`
/// gets the writer, not yet reaped, and its private directory, whenever the
/// journal is pending. Returns how often.
fn lost(
    label: &str,
    group: bool,
    then: impl FnMut(usize, &Path, &mut std::process::Child, &Path),
) -> usize {
    let pair = if group { "group" } else { "passwd" };
    lost_from(label, pair, |_| (), then)
}

/// The same, from files that `prepare` changes in etc first.
fn lost_from(
    label: &str,
    pair: &str,
    prepare: impl Fn(&Path),
    mut then: impl FnMut(usize, &Path, &mut std::process::Child, &Path),
) -> usize {
    let mut pending = 0;
    for stop in 0.. {
        let root = tree(label, true);
        let etc = root.join("etc");
        prepare(&etc);
        let blocked = etc.join(if pair == "passwd" {
            "gshadow+"
        } else {
            "passwd+"
        });
        fs::create_dir(&blocked).unwrap();
        let mut writer = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "commands::tests::a_writer_that_kills_itself"])
            .env(ROOT, &root)
            .env(STEP, format!("{pair} {stop}"))
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // The output ends when the writer and its cleaner have both exited.
        io::copy(writer.stdout.as_mut().unwrap(), &mut io::sink()).unwrap();
        fs::remove_dir(&blocked).unwrap();
        let private = names(&root)
            .into_iter()
            .find(|name| name.starts_with(".account-edit-"))
            .map(|name| etc.join(name));
        if let Some(private) = private {
            if private.join("publishing").exists() {
                then(pending, &root, &mut writer, &private);
                pending += 1;
            }
        }
        let finished = writer.wait().unwrap().success();
        fs::remove_dir_all(&root).unwrap();
        if finished {
            break;
        }
    }
    pending
}

/// The shadow file after `chage -M 30 ann`.
fn limited(shadow: &[u8]) -> Vec<u8> {
    let text = std::str::from_utf8(shadow).unwrap();
    assert!(text.starts_with("ann:!:1::::::\n"), "{text}");
    text.replacen("ann:!:1::::::", "ann:!:1::30::::", 1).into()
}

/// A process ID cannot tell whether a journal is pending. The dead writer may
/// not be reaped yet, and a live process may have its number.
#[test]
fn a_change_after_a_lost_edit_survives_the_undo() {
    for group in [true, false] {
        let pending = lost("later", group, |n, root, writer, private| {
            let state = ["not reaped", "gone", "alive"][n % 3];
            if state != "not reaped" {
                writer.wait().unwrap();
            }
            if state == "alive" {
                // The four locks are links to this file.
                let live = std::process::id();
                fs::write(private.join("pid"), format!("{live}\n")).unwrap();
                let name = format!(".account-edit-{live}");
                fs::rename(private, private.with_file_name(name)).unwrap();
            }
            command(root, "chage -M 30 ann");
            writer.wait().unwrap();
            command(root, "vipw");
            for (name, _, data) in TABLES {
                let mut want = data.to_vec();
                if name == "shadow" {
                    want = limited(data);
                    want.push(b'\n');
                }
                let now = fs::read(root.join("etc").join(name)).unwrap();
                assert!(
                    now == want,
                    "group {group}, {state}, {name}: {}",
                    String::from_utf8_lossy(&now)
                );
            }
            assert!(names(root).is_empty(), "group {group}, {state}");
        });
        assert!(pending >= 3, "{pending}");
    }
}

/// The boot-time merge of factory accounts publishes without a journal. It
/// must undo a lost edit first. Otherwise a later undo takes its accounts for
/// those of the lost edit, or finds other contents than it expects.
#[test]
fn a_factory_merge_after_a_lost_edit_keeps_every_account() {
    // With `next` there already, the merge writes what the lost edit would have.
    let same = [
        (
            "passwd",
            "ann:x:1:10::/:/bin/sh\nnext:x:2:10::/:/bin/sh\n",
            "new:x:4:10::/:/bin/sh\n",
        ),
        (
            "shadow",
            "ann:!:1::::::\nnext:!:1::::::\n",
            "new:!:1::::::\n",
        ),
    ];
    let users = std::str::from_utf8(TABLES[0].2).unwrap();
    let other = [
        ("passwd", users, "svc:x:5:10::/:/bin/sh\n"),
        (
            "shadow",
            "ann:!:1::::::\nbob:!:1::::::\ncat:!:1::::::\n",
            "svc:!:1::::::\n",
        ),
    ];
    for files in [same, other] {
        let prepare = |etc: &Path| {
            for (name, before, _) in files {
                fs::write(etc.join(name), before).unwrap()
            }
        };
        let pending = lost_from("factory", "passwd", prepare, |n, root, writer, _| {
            writer.wait().unwrap();
            let factory = root.join("usr/share/factory/etc");
            fs::create_dir_all(&factory).unwrap();
            for (name, _, row) in files {
                fs::write(factory.join(name), row).unwrap();
            }
            ac::reconcile_system(root, &mut || Ok(())).unwrap();
            command(root, "vipw");
            for (name, before, row) in files {
                let now = fs::read_to_string(root.join("etc").join(name)).unwrap();
                assert_eq!(now, format!("{before}{row}"), "{n}, {name}");
            }
            assert!(names(root).is_empty(), "{n}");
        });
        assert!(pending > 10, "{pending}");
    }
}

/// An editor that ignores the locks can still change a file of the set. The
/// undo then leaves the files alone, and the next writers name the conflict.
#[test]
fn a_conflict_keeps_the_journal_and_the_original_files() {
    let pending = lost("conflict", false, |n, root, writer, private| {
        writer.wait().unwrap();
        let file = |name: &str| root.join("etc").join(name);
        let passwd = fs::read(file("passwd")).unwrap();
        fs::write(file("shadow"), b"hand:!:1::::::\n").unwrap();
        for tool in ["chage -M 30 ann", "vipw"] {
            let done = attempt(root, tool);
            // The test runner prints the error of a failed test there.
            let error = String::from_utf8_lossy(&done.stdout);
            assert!(!done.status.success(), "{n}, {tool}");
            assert!(
                error.contains("shadow changed after a lost edit")
                    && error.contains(private.to_str().unwrap()),
                "{n}, {tool}: {error}"
            );
        }
        assert!(ac::reconcile_system(root, &mut || Ok(())).is_err(), "{n}");
        assert_eq!(
            fs::read(file("shadow")).unwrap(),
            b"hand:!:1::::::\n",
            "{n}"
        );
        assert!(fs::read(file("passwd")).unwrap() == passwd, "{n}");
        assert!(private.join("publishing").exists(), "{n}");
        for (name, _, data) in TABLES {
            let saved = fs::read(private.join(format!("original-{name}"))).unwrap();
            assert_eq!(saved, data, "{n}, {name}");
        }
        // The administrator puts the saved file back, and the undo finishes.
        fs::copy(private.join("original-shadow"), file("shadow")).unwrap();
        command(root, "vipw");
        assert!(original(root), "{n}");
        assert!(names(root).is_empty(), "{n}");
    });
    assert!(pending > 10, "{pending}");
}

/// Where a writer of passwd and shadow stopped.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Stopped {
    /// Some copies are whole and one is not, and no database is replaced.
    Copying,
    /// The copies and the new contents are whole, and no database is replaced.
    Copied,
    Half,
    /// The same, for the `joined` edit of gshadow and group.
    Joined,
    Whole,
    Committed,
    /// The release has deleted some of the copies.
    Released,
}

/// The state that a lost writer leaves, with the files that recovery must give.
fn stopped(label: &str, at: Stopped) -> (PathBuf, Vec<Vec<u8>>) {
    use Stopped::*;
    let none = &mut ac::journal::no_hook;
    let root = tree(label, true);
    let etc = root.join("etc");
    let old = Db::load(&root).unwrap();
    let new = match at {
        Joined => joined(&old),
        _ => edited(&old, false),
    };
    let writes = new.writes(&root, &old).unwrap();
    let private = ac::journal::open(&root, none).unwrap();
    ac::journal::begin(&root, &writes, none).unwrap();
    let replaced = match at {
        Copying | Copied => 0,
        Half | Joined => 1,
        Whole | Committed | Released => 2,
    };
    for (name, _, bytes, _) in &writes[..replaced] {
        fs::write(etc.join(name), bytes).unwrap();
    }
    if matches!(at, Copying | Copied) {
        fs::rename(private.join("publishing"), private.join("editing")).unwrap();
    }
    if at == Copying {
        for (name, ..) in &writes {
            fs::remove_file(private.join(format!("replacement-{name}"))).unwrap();
        }
        fs::write(private.join("editing"), b"").unwrap();
        fs::remove_file(private.join("original-passwd")).unwrap();
        fs::rename(private.join("original-group"), private.join("saving")).unwrap();
        fs::write(private.join("saving"), b"staff:").unwrap();
    }
    if matches!(at, Committed | Released) {
        ac::journal::commit(&root, none).unwrap();
    }
    if at == Released {
        fs::remove_file(etc.join("group.lock")).unwrap();
        fs::remove_file(private.join("original-shadow")).unwrap();
    }
    if matches!(at, Committed | Released) {
        (root.clone(), databases(&root))
    } else {
        (root, TABLES.map(|(_, _, data)| data.to_vec()).into())
    }
}

fn databases(root: &Path) -> Vec<Vec<u8>> {
    TABLES
        .iter()
        .map(|(name, ..)| fs::read(root.join("etc").join(name)).unwrap())
        .collect()
}

/// Return EIO from one step, or from that step and each one after it.
fn failing<'a>(
    stop: usize,
    lasting: bool,
    at: &'a mut usize,
    failed: &'a mut std::collections::BTreeSet<&'static str>,
) -> impl FnMut(&'static str) -> io::Result<()> + 'a {
    move |step| {
        *at += 1;
        if *at == stop || lasting && *at > stop {
            failed.insert(step);
            return Err(io::Error::from_raw_os_error(5));
        }
        Ok(())
    }
}

/// After a failure, the databases are right, or the four originals are still
/// saved and the journal still says so.
fn recoverable(root: &Path, want: &[Vec<u8>], context: &str) {
    if databases(root) == want {
        return;
    }
    let private = names(root)
        .into_iter()
        .find(|name| name.starts_with(".account-edit-"));
    let private = private.unwrap_or_else(|| panic!("{context}: the saved copies are lost"));
    let private = root.join("etc").join(private);
    assert!(private.join("publishing").exists(), "{context}");
    for (name, _, data) in TABLES {
        let saved = fs::read(private.join(format!("original-{name}"))).unwrap();
        assert!(saved == data, "{context}: saved {name}");
    }
}

/// The review's case is a failed lookup of the writer's PID file. This fails
/// each step of recovery and release, once and from there on.
#[test]
fn an_error_at_any_step_of_recovery_loses_nothing() {
    use Stopped::*;
    let mut failed = std::collections::BTreeSet::new();
    let mut lost = Vec::new();
    for state in [Copying, Copied, Half, Committed, Released] {
        for lasting in [false, true] {
            for stop in 1.. {
                let (root, want) = stopped("error", state);
                let context = format!("{state:?}, step {stop}, lasting {lasting}");
                let mut at = 0;
                let done =
                    ac::journal::reclaim(&root, &mut failing(stop, lasting, &mut at, &mut failed));
                let finished = at < stop;
                let check = std::panic::catch_unwind(|| {
                    if finished {
                        done.unwrap();
                    } else {
                        recoverable(&root, &want, &context);
                        let why = done.expect_err(&context);
                        assert!(why.contains("etc/.account-edit-"), "{context}: {why}");
                        ac::journal::reclaim(&root, &mut ac::journal::no_hook).unwrap();
                    }
                    assert!(databases(&root) == want, "{context}");
                    assert!(names(&root).is_empty(), "{context}: {:?}", names(&root));
                });
                if check.is_err() {
                    lost.push(context);
                }
                fs::remove_dir_all(&root).unwrap();
                if finished {
                    break;
                }
            }
        }
    }
    assert!(lost.is_empty(), "{} of the steps: {lost:#?}", lost.len());
    let kinds = [
        "list", "look up", "publish", "read", "rename", "sync", "unlink",
    ];
    assert_eq!(failed.into_iter().collect::<Vec<_>>(), kinds);
}

/// A commit that cannot read the files back does not keep the set, and it
/// leaves the files and the journal as they are.
#[test]
fn an_error_at_any_step_of_the_commit_loses_nothing() {
    for lasting in [false, true] {
        for stop in 1.. {
            let (root, original) = stopped("commit", Stopped::Whole);
            let new = databases(&root);
            let (mut at, mut failed) = (0, Default::default());
            let done =
                ac::journal::commit(&root, &mut failing(stop, lasting, &mut at, &mut failed));
            let finished = at < stop;
            assert_eq!(done.is_ok(), finished, "step {stop}");
            assert!(databases(&root) == new, "step {stop}");
            ac::journal::reclaim(&root, &mut ac::journal::no_hook).unwrap();
            // The last step follows the rename that decides the commit.
            let now = databases(&root);
            assert!(now == new || now == original && !finished, "step {stop}");
            assert!(names(&root).is_empty(), "step {stop}");
            fs::remove_dir_all(&root).unwrap();
            if finished {
                break;
            }
        }
    }
}

/// Each path under `dir`, with the bytes of the files.
fn contents(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(contents(&path));
            found.push((path, Vec::new()));
        } else if !path.ends_with(".pwd.lock") {
            let bytes = fs::read(&path).unwrap();
            found.push((path, bytes));
        }
    }
    found.sort();
    found
}

/// Recovery refuses a state that it cannot account for, and leaves it alone.
#[test]
fn an_unexpected_state_is_refused_and_left_as_it_is() {
    type Change = fn(&Path, &Path);
    let changes: [(&str, Stopped, Change); 18] = [
        ("a lock is gone", Stopped::Half, |etc, _| {
            fs::remove_file(etc.join("group.lock")).unwrap()
        }),
        ("every lock is gone", Stopped::Half, |etc, _| {
            for name in ["passwd", "shadow", "group", "gshadow"] {
                fs::remove_file(etc.join(format!("{name}.lock"))).unwrap()
            }
        }),
        ("the PID file is gone", Stopped::Half, |_, private| {
            fs::remove_file(private.join("pid")).unwrap()
        }),
        ("the journal is gone", Stopped::Half, |_, private| {
            fs::remove_file(private.join("publishing")).unwrap()
        }),
        ("a saved copy is gone", Stopped::Half, |_, private| {
            fs::remove_file(private.join("original-shadow")).unwrap()
        }),
        ("the new contents are gone", Stopped::Half, |_, private| {
            fs::remove_file(private.join("replacement-shadow")).unwrap()
        }),
        ("a file of the set changed", Stopped::Half, |etc, _| {
            fs::write(etc.join("passwd"), b"hand:x:9:10::/:/bin/sh\n").unwrap()
        }),
        ("another file changed", Stopped::Half, |etc, _| {
            fs::write(etc.join("group"), b"staff:x:10:\n").unwrap()
        }),
        ("a file is gone", Stopped::Half, |etc, _| {
            fs::remove_file(etc.join("gshadow")).unwrap()
        }),
        ("a change after the copies", Stopped::Copying, |etc, _| {
            fs::write(etc.join("shadow"), b"hand:!:1::::::\n").unwrap()
        }),
        (
            "a lock went during the copying",
            Stopped::Copying,
            |etc, _| fs::remove_file(etc.join("group.lock")).unwrap(),
        ),
        ("the first copy is gone", Stopped::Copying, |_, private| {
            fs::remove_file(private.join("original-shadow")).unwrap()
        }),
        (
            "no state file, and no edit published",
            Stopped::Copied,
            |_, private| fs::remove_file(private.join("editing")).unwrap(),
        ),
        ("the last copy is gone", Stopped::Copied, |_, private| {
            fs::remove_file(private.join("original-passwd")).unwrap()
        }),
        (
            "one of the new contents is gone",
            Stopped::Copied,
            |_, private| fs::remove_file(private.join("replacement-passwd")).unwrap(),
        ),
        ("a saved copy is cut short", Stopped::Half, |_, private| {
            fs::write(private.join("original-shadow"), b"ann:!").unwrap()
        }),
        ("two state files", Stopped::Half, |_, private| {
            fs::write(private.join("settled"), b"").unwrap()
        }),
        (
            "a whole set and no PID file",
            Stopped::Whole,
            |_, private| fs::remove_file(private.join("pid")).unwrap(),
        ),
    ];
    let mut wrong = Vec::new();
    for (what, state, change) in changes {
        let (root, _) = stopped("refused", state);
        let etc = root.join("etc");
        let private = etc.join(format!(".account-edit-{}", std::process::id()));
        change(&etc, &private);
        let before = contents(&etc);
        for tool in ["chage -M 30 ann", "vipw"] {
            let done = attempt(&root, tool);
            let error = String::from_utf8_lossy(&done.stdout);
            if done.status.success()
                || !error.contains(private.to_str().unwrap())
                || contents(&etc) != before
            {
                wrong.push(format!("{what}, {tool}"));
            }
        }
        fs::remove_dir_all(&root).unwrap();
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// An editor that ignores the locks can change a file before the commit.
#[test]
fn a_commit_refuses_files_that_do_not_read_back() {
    let (root, _) = stopped("unread", Stopped::Whole);
    let etc = root.join("etc");
    fs::write(etc.join("passwd"), b"hand:x:9:10::/:/bin/sh\n").unwrap();
    let before = contents(&etc);
    assert!(ac::journal::commit(&root, &mut ac::journal::no_hook).is_err());
    assert!(ac::journal::reclaim(&root, &mut ac::journal::no_hook).is_err());
    assert!(contents(&etc) == before);
    fs::remove_dir_all(&root).unwrap();
}

/// Recovery when its nth lookup says once that the file is absent. True in the
/// second place means that it did not get that far.
fn missed(root: &Path, nth: usize) -> (Result<()>, bool) {
    let mut at = 0;
    let done = ac::journal::reclaim(root, &mut |step| {
        at += usize::from(step == "look up");
        if step == "look up" && at == nth {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(())
    });
    (done, at < nth)
}

/// The review's case: the writer is killed, its cleaner cannot undo the edit,
/// and then `publishing` is deleted, or its lookup returns ENOENT.
#[test]
fn a_published_file_without_the_marker_is_refused() {
    let mut wrong = Vec::new();
    let mut half = 0;
    lost_from(
        "marker",
        "joined",
        |_| (),
        |n, root, writer, private| {
            writer.wait().unwrap();
            let etc = root.join("etc");
            let named = private.to_str().unwrap();
            let replaced = !original(root);
            half += usize::from(replaced && fs::read(etc.join("group")).unwrap() == TABLES[2].2);
            let mut before = contents(&etc);
            let listed = fs::read(private.join("publishing")).unwrap();
            assert!(listed.starts_with(b"original-shadow "), "{listed:?}");
            // Lookups of the private directory, the eight possible files, and
            // the state file.
            let (done, _) = missed(root, 10);
            if !done.is_err_and(|why| why.contains(named)) || contents(&etc) != before {
                wrong.push(format!("{n}, ENOENT"));
                return;
            }
            fs::remove_file(private.join("publishing")).unwrap();
            before.retain(|(path, _)| !path.ends_with("publishing"));
            let mut refused = |before: &[_], tool| {
                let done = attempt(root, tool);
                let error = String::from_utf8_lossy(&done.stdout);
                let kept = contents(&etc) == before;
                if done.status.success() || !error.contains(named) || !kept {
                    wrong.push(format!("{n}, {tool}"));
                    return false;
                }
                true
            };
            if !refused(&before, "chage -l ann") || !refused(&before, "vigr") {
                return;
            }
            // The administrator puts the saved files back. The journal is still
            // not whole, so the directory and the locks go by hand too.
            for name in ["gshadow", "group"] {
                let saved = fs::read(private.join(format!("original-{name}"))).unwrap();
                fs::write(etc.join(name), saved).unwrap();
            }
            if !refused(&contents(&etc), "chage -l ann") {
                return;
            }
            fs::rename(private, root.join("kept")).unwrap();
            for name in ["passwd", "shadow", "group", "gshadow"] {
                fs::remove_file(etc.join(format!("{name}.lock"))).unwrap();
            }
            command(root, "chage -l ann");
            assert!(original(root) && names(root).is_empty(), "{n}");
        },
    );
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert!(half > 0);
}

/// Issue #4215: the state file and both new contents are deleted by hand, and
/// the old gshadow is the start of the published one.
#[test]
fn a_published_file_with_only_the_originals_left_is_refused() {
    let mut wrong = Vec::new();
    let mut half = 0;
    lost_from(
        "originals",
        "joined",
        |_| (),
        |n, root, writer, private| {
            writer.wait().unwrap();
            let etc = root.join("etc");
            let changed = |t: &(&str, u32, &[u8])| fs::read(etc.join(t.0)).unwrap() != t.2;
            if !changed(&TABLES[3]) || changed(&TABLES[2]) {
                return;
            }
            half += 1;
            for name in ["publishing", "replacement-group", "replacement-gshadow"] {
                fs::remove_file(private.join(name)).unwrap();
            }
            let before = contents(&etc);
            for tool in ["chage -l ann", "vigr"] {
                let done = attempt(root, tool);
                let error = String::from_utf8_lossy(&done.stdout);
                if done.status.success()
                    || !error.contains(private.to_str().unwrap())
                    || contents(&etc) != before
                {
                    wrong.push(format!("{n}, {tool}"));
                    return;
                }
            }
        },
    );
    assert!(wrong.is_empty(), "{} of {half}: {wrong:#?}", wrong.len());
    assert!(half > 0);
}

/// Remove each combination of the files in the journal of a pending set. The
/// files and what is left of the journal stay as they are.
#[test]
fn a_journal_without_some_of_its_files_is_refused() {
    let mut wrong = Vec::new();
    for replaced in [true, false] {
        let mut laid = None;
        for set in 1.. {
            let root = laid
                .take()
                .unwrap_or_else(|| stopped("subset", Stopped::Joined).0);
            let etc = root.join("etc");
            if !replaced {
                fs::write(etc.join("gshadow"), TABLES[3].2).unwrap();
            }
            let private = etc.join(format!(".account-edit-{}", std::process::id()));
            let aside = root.join("aside");
            fs::create_dir_all(&aside).unwrap();
            let mut files: Vec<_> = fs::read_dir(&private)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            files.sort();
            assert_eq!(files.len(), 8, "{files:?}");
            // Without any file there is no journal to keep.
            if set == (1 << files.len()) - 1 {
                fs::remove_dir_all(&root).unwrap();
                break;
            }
            let gone: Vec<_> = (0..files.len())
                .filter(|i| set >> i & 1 == 1)
                .map(|i| &files[i])
                .collect();
            for name in &gone {
                fs::rename(private.join(name), aside.join(name)).unwrap();
            }
            let before = contents(&etc);
            let done = ac::journal::reclaim(&root, &mut ac::journal::no_hook);
            let named = done.is_err_and(|why| why.contains(private.to_str().unwrap()));
            if named && contents(&etc) == before {
                for name in &gone {
                    fs::rename(aside.join(name), private.join(name)).unwrap();
                }
                laid = Some(root);
            } else {
                wrong.push(format!("replaced {replaced}, without {gone:?}"));
                fs::remove_dir_all(&root).unwrap();
            }
        }
    }
    assert!(wrong.is_empty(), "{} not refused: {wrong:#?}", wrong.len());
}

/// Each lookup of recovery says once that a file is absent, for each state.
#[test]
fn a_file_that_a_lookup_misses_loses_nothing() {
    use Stopped::*;
    let mut lost = Vec::new();
    for state in [Copied, Half, Joined, Committed] {
        for nth in 1.. {
            let (root, want) = stopped("missed", state);
            let (_, finished) = missed(&root, nth);
            let context = format!("{state:?}, lookup {nth}");
            if std::panic::catch_unwind(|| recoverable(&root, &want, &context)).is_err() {
                lost.push(context);
            }
            fs::remove_dir_all(&root).unwrap();
            if finished {
                break;
            }
        }
    }
    assert!(lost.is_empty(), "{lost:#?}");
}

#[test]
fn wave8_batch_cost_and_opaque_bytes() {
    let root = tree("batch-cost", false);
    for (cmd, data) in [
        (
            "newusers",
            &b"ann:abcdefgh\xff:1:10:note\xfe:/:/bin/sh\n"[..],
        ),
        ("chgpasswd", b"staff:abcdefgh\xff\n"),
    ] {
        let result = pinned(&root, cmd, data);
        assert!(result.status.success(), "{cmd} {result:?}");
    }
    let db = snapshot(&root).unwrap();
    assert_eq!(db.users[0][4], b"note\xfe");
    let group = &db.secrets.as_ref().unwrap()[0][1];
    for field in [&db.passwords[0][1], group] {
        assert!(field.starts_with(b"$6$rounds=500000$"));
        passwords::verify(field, &Secret(b"abcdefgh\xff".to_vec())).unwrap();
    }
    assert_ne!(group, &db.passwords[0][1]);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn wave8_roundtrip_without_a_previous_private_table() {
    let root = tree("roundtrip", true);
    for (tool, file, original) in [
        ("pw", "passwd", &b"ann:!:1:10:opaque\xff:/:/bin/sh\n"[..]),
        ("grp", "group", &b"staff:!:10:ann\n"[..]),
    ] {
        let plain = root.join("etc").join(file);
        let protected = root
            .join("etc")
            .join(if tool == "pw" { "shadow" } else { "gshadow" });
        fs::write(&plain, original).unwrap();
        fs::remove_file(&protected).unwrap();
        for action in ["conv", "unconv"] {
            let result = attempt(&root, &format!("{tool}{action}"));
            assert!(result.status.success(), "{result:?}");
            assert_eq!(protected.exists(), action == "conv");
        }
        assert_eq!(fs::read(plain).unwrap(), original);
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn system_accounts_omit_the_regular_maximum_age() {
    let root = tree("system-age", false);
    fs::write(root.join("etc/login.defs"), b"PASS_MAX_DAYS 90\n").unwrap();
    let result = pinned(&root, "newusers -r", b"service::::Service:/:/bin/sh\n");
    assert!(result.status.success(), "{result:?}");
    let db = snapshot(&root).unwrap();
    assert!(db.passwords[lookup(&db.passwords, b"service").unwrap()][4].is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn wave8_pwunconv_preserves_live_login() {
    let root = tree("live-unconv", true);
    let result = convert::run(&root, "pwunconv", true);
    assert_eq!(
        result.unwrap_err(),
        "login requires shadow, use -R with an offline tree"
    );
    assert!(original(&root));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn wave8_pwunconv_offline_diagnosis() {
    let root = tree("offline-unconv", true);
    convert::run(&root, "pwunconv", false).unwrap();
    assert_eq!(Db::load(&root).err().unwrap(), "missing shadow");
    fs::remove_dir_all(root).unwrap();
}
