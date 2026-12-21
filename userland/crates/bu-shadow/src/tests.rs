use super::*;
use std::os::unix::{ffi::OsStringExt, fs::PermissionsExt};

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap()
    }
}
impl Fixture {
    fn new(label: &str) -> Self {
        let root = std::env::current_dir()
            .unwrap()
            .join(format!("test-{label}-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let f = Self(root);
        for dir in ["etc", "home", "bin"] {
            let p = f.0.join(dir);
            fs::create_dir(&p).unwrap();
            fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
        }
        f.put("passwd", "a:x:1000:1000::/home/a:/bin/bsh\n");
        f.put("group", "a:x:1000:\n");
        f.put("shadow", "a:!:1:0:99999:7:::\n");
        f.put("shells", "/bin/bsh\n");
        fs::write(f.0.join("bin/bsh"), b"").unwrap();
        f
    }
    fn put(&self, n: &str, s: &str) {
        let p = self.0.join("etc").join(n);
        fs::write(&p, s).unwrap();
        fs::set_permissions(
            p,
            fs::Permissions::from_mode(if n == "shadow" { 0o600 } else { 0o644 }),
        )
        .unwrap();
    }
    fn cmd(&self, t: &str, argv: &[&[u8]]) -> Result<()> {
        let v: Vec<_> = argv
            .iter()
            .map(|x| OsString::from_vec(x.to_vec()))
            .collect();
        let args = Args(bu_opt::getopt_native(options::options(t).1, &v).unwrap());
        run(t, &args, &self.0, argv.last().unwrap(), false)
    }
}
#[test]
fn byte_comment() {
    let f = Fixture::new("comment");
    f.cmd("useradd", &[b"-c", b"Jos\xe9", b"jose"]).unwrap();
    assert!(fs::read(f.0.join("etc/passwd")).unwrap().contains(&0xe9));
    let db = ac::Database::read_for_login(&f.0).unwrap();
    assert!(db.account("a").is_some() && db.shadow("a").is_some());
    let factory = f.0.join("usr/share/factory/etc");
    fs::create_dir_all(&factory).unwrap();
    let system = b"svc:x:101:1000::/:/bin/bsh\n";
    fs::write(factory.join("passwd"), system).unwrap();
    ac::reconcile_system(&f.0, &mut || Ok(())).unwrap();
    let bytes = fs::read(f.0.join("etc/passwd")).unwrap();
    assert!(bytes.ends_with(system));
    let row = bytes
        .split(|&b| b == b'\n')
        .find(|r| r.starts_with(b"jose:"))
        .unwrap();
    assert_eq!(parse::Passwd::parse(row).unwrap().fields[4], b"Jos\xe9");
}

#[test]
fn late_write() {
    let f = Fixture::new("write");
    let shadow = f.0.join("etc/shadow");
    let before = fs::read(&shadow).unwrap();
    fs::create_dir(f.0.join("etc/passwd+")).unwrap();
    assert!(f.cmd("usermod", &[b"-l", b"renamed", b"a"]).is_err());
    assert_eq!(fs::read(shadow).unwrap(), before);
    assert!(!f.0.join("etc/shadow+").exists());
}

#[test]
fn unrelated_rows() {
    let f = Fixture::new("unrelated");
    f.put(
        "shadow",
        &"a:!:1:0:99999:7:::\nother:$5$salt$HASH:1:0:99999:7:::\n".replace("HASH", &"A".repeat(43)),
    );
    f.put("group", "a:x:1000:\nstaff:x:1100:absent\n");
    f.cmd("useradd", &[b"new"]).unwrap();
    assert!(f.cmd("useradd", &[b"absent"]).is_err());
    assert!(fs::read_to_string(f.0.join("etc/shadow"))
        .unwrap()
        .contains("other:$5$"));
    f.cmd("groupdel", &[b"staff"]).unwrap();
}

#[test]
fn pwck_reports_all() {
    let f = Fixture::new("check");
    f.put("shadow", "a:!:1:0:99999:7:::\nextra:!:1:0:99999:7:::\n");
    let message = f.cmd("pwck", &[b"-r"]).unwrap_err();
    assert!(
        message.contains("/home/a") && message.contains("shadow") && message.contains("extra"),
        "{message}"
    );
}

/// login.defs(5) takes -1, no limit, for an aging key it does not set, so
/// the new shadow row leaves those fields empty, as the reference does.
#[test]
fn unset_aging_keys_stay_empty() {
    let f = Fixture::new("aging");
    f.cmd("useradd", &[b"b"]).unwrap();
    fs::write(f.0.join("etc/login.defs"), b"PASS_MAX_DAYS 90\n").unwrap();
    f.cmd("useradd", &[b"c"]).unwrap();
    let shadow = fs::read(f.0.join("etc/shadow")).unwrap();
    let aging = |user: &[u8]| {
        let row = shadow.split(|b| *b == b'\n').find(|r| r.starts_with(user)).unwrap();
        row.split(|b| *b == b':').skip(3).take(3).map(<[u8]>::to_vec).collect::<Vec<_>>()
    };
    assert_eq!(aging(b"b:"), [&b""[..], b"", b""]);
    assert_eq!(aging(b"c:"), [&b""[..], b"90", b""]);
}

#[test]
fn system_round_trip() {
    let f = Fixture::new("system");
    f.cmd("useradd", &[b"-r", b"svc"]).unwrap();
    f.cmd("userdel", &[b"svc"]).unwrap();
    assert!(index(&Db::load(&f.0).unwrap().users, b"svc").is_none());
}
#[test]
fn existing_home() {
    let f = Fixture::new("existing");
    fs::create_dir(f.0.join("home/b")).unwrap();
    fs::create_dir(f.0.join("etc/skel")).unwrap();
    fs::write(f.0.join("etc/skel/default"), b"text").unwrap();
    f.cmd("useradd", &[b"-m", b"b"]).unwrap();
    assert!(!f.0.join("home/b/default").exists());
    assert!(index(&Db::load(&f.0).unwrap().users, b"b").is_some());
}
#[test]
fn above_gaps() {
    let f = Fixture::new("gaps");
    f.cmd("useradd", &[b"-u", b"1002", b"z"]).unwrap();
    f.cmd("useradd", &[b"b"]).unwrap();
    f.cmd("groupadd", &[b"team"]).unwrap();
    let db = Db::load(&f.0).unwrap();
    assert_eq!(db.users.last().unwrap()[2], b"1003");
    assert_eq!(db.groups.last().unwrap()[2], b"1004");
}

#[test]
fn move_and_remove() {
    let f = Fixture::new("move");
    let uid = bu_sys::user_ids().1.max(1);
    f.put("passwd", &format!("a:x:{uid}:1000::/home/a:/bin/bsh\n"));
    let home = f.0.join("home/a");
    let mail = f.0.join("var/mail/a");
    fs::create_dir(&home).unwrap();
    fs::write(home.join("kept"), b"contents").unwrap();
    fs::create_dir_all(mail.parent().unwrap()).unwrap();
    fs::write(&mail, b"mail").unwrap();
    if bu_sys::user_ids().1 == 0 {
        for p in [&home, &mail] {
            std::os::unix::fs::chown(p, Some(uid), None).unwrap();
        }
    }
    f.cmd("usermod", &[b"-d", b"/home/b", b"-m", b"a"]).unwrap();
    assert!(!home.exists());
    assert_eq!(fs::read(f.0.join("home/b/kept")).unwrap(), b"contents");
    f.cmd("userdel", &[b"-r", b"a"]).unwrap();
    assert!(!mail.exists());
    assert!(!f.0.join("home/b").exists());
}

#[test]
fn command_status() {
    let f = Fixture::new("status");
    let cases: &[(&str, &[&[u8]], u8)] = &[
        ("useradd", &[b"a"], 9),
        ("groupadd", &[b"a"], 9),
        ("useradd", &[b"-u", b"1000", b"b"], 4),
        ("groupadd", &[b"-g", b"1000", b"b"], 4),
        ("useradd", &[b"-g", b"missing", b"b"], 6),
        ("useradd", &[b"-u", b"abc", b"b"], 3),
        ("userdel", &[b"missing"], 6),
        ("usermod", &[b"missing"], 6),
        ("groupdel", &[b"missing"], 6),
        ("groupmod", &[b"missing"], 6),
        ("groupdel", &[b"a"], 8),
    ];
    for &(tool, args, status) in cases {
        let error = f.cmd(tool, args).unwrap_err();
        assert_eq!(exit_status(tool, &error), status, "{tool}: {error}");
    }
    assert_eq!(
        main(
            "useradd",
            "0.0.0",
            ["useradd", "--bogus"].into_iter().map(OsString::from)
        ),
        ExitCode::from(2)
    );
}

#[test]
fn failed_second_rename_restores_shadow() {
    let f = Fixture::new("rollback");
    let _lock = ac::Lock::acquire_prefix(&f.0).unwrap();
    let shadow = f.0.join("etc/shadow");
    let original = fs::read(&shadow).unwrap();
    let passwd = f.0.join("etc/passwd");
    fs::remove_file(&passwd).unwrap();
    fs::create_dir(passwd).unwrap();
    let writes = [
        ("shadow", 0o600, b"changed".to_vec(), original.clone()),
        ("passwd", 0o644, b"new".to_vec(), vec![]),
    ];
    assert!(ac::replace_set(&f.0, &writes, &mut || Ok(())).is_err());
    assert_eq!(fs::read(shadow).unwrap(), original);
    assert!(!f.0.join("etc/passwd+").exists());
}
