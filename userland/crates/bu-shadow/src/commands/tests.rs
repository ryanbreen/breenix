use super::*;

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

/// The writer that `publish_and_die` starts. A normal run passes without it.
#[test]
fn a_writer_that_kills_itself() {
    let (Some(root), Ok(plan)) = (std::env::var_os(ROOT), std::env::var(STEP)) else {
        return;
    };
    let (pair, stop) = plan.split_once(' ').unwrap();
    let (root, stop) = (PathBuf::from(root), stop.parse::<usize>().unwrap());
    let old = snapshot(&root).unwrap();
    let mut at = 0;
    let mut step = || {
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
        publish_at(&root, &old, &edited(&old, pair == "group"), &mut step)?;
        step()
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
        // Each rename and sync is a step. Only the commit itself keeps the edit.
        assert!(outcomes.len() > 20, "{pair}: {outcomes:?}");
        assert_eq!(
            outcomes.iter().filter(|new| **new).count(),
            2,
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
    crate::execute(&tool, &argv).unwrap()
}

/// Run an account command, with an editor that leaves the file as it is.
fn command(root: &Path, line: &str) {
    let done = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "commands::tests::a_command_in_its_own_process"])
        .env(ROOT, root)
        .env(COMMAND, line)
        .env("VISUAL", "true")
        .output()
        .unwrap();
    assert!(done.status.success(), "{line}: {done:?}");
}

/// Kill a publication at each step, with a cleaner that cannot undo it. `then`
/// gets the writer, not yet reaped, and its private directory, whenever the
/// journal is pending and a database has changed. Returns how often.
fn lost(
    label: &str,
    group: bool,
    mut then: impl FnMut(usize, &Path, &mut std::process::Child, &Path),
) -> usize {
    let mut pending = 0;
    for stop in 0.. {
        let root = tree(label, true);
        let etc = root.join("etc");
        let blocked = etc.join(if group { "passwd+" } else { "gshadow+" });
        fs::create_dir(&blocked).unwrap();
        let pair = if group { "group" } else { "passwd" };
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
            if private.join("publishing").exists() && !original(&root) {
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

/// The account functions of libbreenix take the record lock and do not know
/// the journal. The undo must not replace what they wrote.
#[test]
fn an_undo_leaves_a_later_change_alone() {
    for group in [true, false] {
        let pending = lost("foreign", group, |n, root, _, _| {
            let file = |name: &str| fs::read(root.join("etc").join(name)).unwrap();
            let shadow = limited(&file("shadow"));
            let lock = ac::Lock::acquire_prefix(root).unwrap();
            ac::replace(root, "shadow", &shadow, 0o600, &mut || Ok(())).unwrap();
            drop(lock);
            let passwd = file("passwd");
            // The half of a user edit that stays may be refused here.
            let read = snapshot(root);
            assert!(file("shadow") == shadow, "group {group}, {n}");
            if group {
                read.unwrap();
                for (name, _, data) in TABLES.iter().filter(|t| t.0 != "shadow") {
                    assert!(file(name) == *data, "{n}, {name}");
                }
            }
            assert!(file("passwd") == passwd, "group {group}, {n}");
            assert!(names(root).is_empty(), "group {group}, {n}");
        });
        assert!(pending >= 3, "{pending}");
    }
}
