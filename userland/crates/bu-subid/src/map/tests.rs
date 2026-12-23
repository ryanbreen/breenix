//! A map needs a set-user-ID program and a user namespace, which a capture
//! cannot give, so a fake system stands in for them here. The texts and the
//! decisions are shadow 4.17.5's, observed as a black box in the pinned image
//! (tools/bcapture/linux.Dockerfile), but where a comment says otherwise.
use super::*;
use std::{cell::RefCell, rc::Rc};

const ALICE: Ids = Ids { uid: 1000, gid: 1000 };
const RANGES: &str = "alice:100000:65536\n1000:300000:10\nalice:300010:10\nbob:200000:65536\n\
    alice:0x70000:010\nalice: 600000:5\nalice:610000:5:x\nalice:620000\nalice:-5:10\nalice:630000:5 \n\
    #alice:640000:5\nALICE:650000:5\n:660000:5\nalice:4294967290:100\n";

/// What a run did to the target, in order.
type Writes = Rc<RefCell<Vec<(String, String)>>>;

struct Fake {
    caller: Ids,
    name: &'static str,
    /// The gid of the caller's account, or no account.
    account: Option<u32>,
    owner: Ids,
    ranges: Option<&'static str>,
    setgroups: Option<&'static str>,
    refuse: Option<i32>,
    writes: Writes,
}

impl Default for Fake {
    fn default() -> Self {
        Self {
            caller: ALICE,
            name: "alice",
            account: Some(1000),
            owner: ALICE,
            ranges: Some(RANGES),
            setgroups: Some("allow\n"),
            refuse: None,
            writes: Writes::default(),
        }
    }
}

struct FakeTarget {
    owner: Ids,
    setgroups: Option<&'static str>,
    refuse: Option<i32>,
    writes: Writes,
}

impl System for Fake {
    type Target = FakeTarget;
    fn caller(&mut self) -> io::Result<Ids> {
        Ok(self.caller)
    }
    fn account(&mut self, uid: u32) -> Option<User> {
        Some(User { name: self.name.into(), uid, gid: self.account?, ..User::default() })
    }
    fn ranges(&mut self, _: Kind) -> io::Result<Vec<u8>> {
        self.ranges.map(|text| text.as_bytes().to_vec()).ok_or(io::ErrorKind::NotFound.into())
    }
    fn open(&mut self, pid: u32) -> io::Result<FakeTarget> {
        if pid != 42 {
            return Err(io::Error::from_raw_os_error(2));
        }
        Ok(FakeTarget {
            owner: self.owner,
            setgroups: self.setgroups,
            refuse: self.refuse,
            writes: self.writes.clone(),
        })
    }
}

impl Target for FakeTarget {
    fn owner(&self) -> io::Result<Ids> {
        Ok(self.owner)
    }
    fn setgroups(&self) -> io::Result<Vec<u8>> {
        self.setgroups.map(|text| text.as_bytes().to_vec()).ok_or(io::Error::from_raw_os_error(2))
    }
    fn write(&self, name: &str, text: &[u8]) -> io::Result<()> {
        if let Some(errno) = self.refuse {
            return Err(io::Error::from_raw_os_error(errno));
        }
        self.writes.borrow_mut().push((name.into(), String::from_utf8(text.to_vec()).unwrap()));
        Ok(())
    }
}

/// The status, the errors, and what was written to the target.
fn call(kind: Kind, mut fake: Fake, args: &str) -> (u8, String, Vec<(String, String)>) {
    let args: Vec<OsString> = args.split(' ').filter(|word| !word.is_empty()).map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(kind, "0", &args, &mut fake, &mut out, &mut err);
    assert!(out.is_empty());
    let writes = fake.writes.borrow().clone();
    (status, String::from_utf8(err).unwrap(), writes)
}

fn granted(kind: Kind, args: &str) -> Vec<(String, String)> {
    let (status, err, writes) = call(kind, Fake::default(), args);
    assert_eq!((status, err.as_str()), (0, ""), "{args}");
    writes
}

/// A refusal, which leaves the target as it was.
fn refusal(kind: Kind, fake: Fake, args: &str) -> String {
    let (status, err, writes) = call(kind, fake, args);
    assert_eq!((status, writes), (1, Vec::new()), "{args}");
    err
}

fn file(name: &str, text: &str) -> (String, String) {
    (name.into(), text.into())
}

const USAGE: &str = "usage: newuidmap <pid> <uid> <loweruid> <count> [ <uid> <loweruid> <count> ] ... \n";

#[test]
fn own_id_and_listed_ranges_are_mapped_in_one_write() {
    assert_eq!(granted(Kind::User, "42 0 1000 1"), [file("uid_map", "0 1000 1\n")]);
    assert_eq!(
        granted(Kind::User, "42 1 100000 65536 0 1000 1"),
        [file("uid_map", "1 100000 65536\n0 1000 1\n")]
    );
    // Two lines, one by name and one by number, that meet at 300010.
    assert_eq!(granted(Kind::User, "42 0 300005 10"), [file("uid_map", "0 300005 10\n")]);
    // The numbers of the command line and of the file, in base 0.
    assert_eq!(granted(Kind::User, "42 0 0x186a0 010"), [file("uid_map", "0 100000 8\n")]);
    assert_eq!(granted(Kind::User, "42 0 458752 8"), [file("uid_map", "0 458752 8\n")]);
    assert_eq!(granted(Kind::User, "42 0 600000 5"), [file("uid_map", "0 600000 5\n")]);
    assert_eq!(granted(Kind::User, "42 0 610000 5"), [file("uid_map", "0 610000 5\n")]);
}

#[test]
fn ids_outside_the_callers_ranges_are_refused() {
    for (args, range) in [
        ("42 0 100000 65537", "[0-65537) -> [100000-165537)"),
        ("42 0 99999 10", "[0-10) -> [99999-100009)"),
        ("42 0 1000 2", "[0-2) -> [1000-1002)"),
        ("42 0 0 1", "[0-1) -> [0-1)"),
        // Another user's range, and one whose owner is empty.
        ("42 0 200000 1", "[0-1) -> [200000-200001)"),
        ("42 0 660000 1", "[0-1) -> [660000-660001)"),
        // Lines that do not parse, and names in another case.
        ("42 0 620000 1", "[0-1) -> [620000-620001)"),
        ("42 0 630000 5", "[0-5) -> [630000-630005)"),
        ("42 0 650000 5", "[0-5) -> [650000-650005)"),
        // One bad range among good ones refuses them all.
        ("42 0 1000 1 1 100000 5 6 0 1", "[6-7) -> [0-1)"),
    ] {
        let expected = format!("newuidmap: uid range {range} not allowed\n");
        assert_eq!(refusal(Kind::User, Fake::default(), args), expected);
        let expected = format!("newgidmap: gid range {range} not allowed\n");
        assert_eq!(refusal(Kind::Group, Fake::default(), args), expected);
    }
}

#[test]
fn an_account_named_by_digits_has_no_claim_to_that_users_lines() {
    // The reference takes the name as it is. User 2000 must not get what the
    // file gives user 1000.
    let id = Ids { uid: 2000, gid: 2000 };
    let fake = Fake { caller: id, owner: id, account: Some(2000), name: "1000", ..Fake::default() };
    assert!(refusal(Kind::User, fake, "42 0 300000 1").ends_with("not allowed\n"));
}

#[test]
fn the_process_must_be_the_callers() {
    let mismatch = |uids: &str, gids: &str| {
        format!("newuidmap: Target process is owned by a different user: {uids}, {gids}\n")
    };
    let root = Ids { uid: 0, gid: 0 };
    let gids = "gid:1000 pw_gid:1000 st_gid:1000";
    let fake = Fake { owner: Ids { uid: 1001, gid: 1000 }, ..Fake::default() };
    assert_eq!(refusal(Kind::User, fake, "42 0 1000 1"), mismatch("uid:1000 pw_uid:1000 st_uid:1001", gids));
    let fake = Fake { owner: Ids { uid: 1000, gid: 1500 }, ..Fake::default() };
    let gids = "gid:1000 pw_gid:1000 st_gid:1500";
    assert_eq!(refusal(Kind::User, fake, "42 0 1000 1"), mismatch("uid:1000 pw_uid:1000 st_uid:1000", gids));
    // Root is no exception, and neither is a caller in another group.
    let fake = Fake { caller: root, account: Some(0), ..Fake::default() };
    let gids = "gid:0 pw_gid:0 st_gid:1000";
    assert_eq!(refusal(Kind::User, fake, "42 0 1000 1"), mismatch("uid:0 pw_uid:0 st_uid:1000", gids));
    let other = Ids { uid: 1000, gid: 1500 };
    let fake = Fake { caller: other, owner: other, ..Fake::default() };
    assert!(refusal(Kind::Group, fake, "42 0 1500 1").contains("gid:1500 pw_gid:1000 st_gid:1500"));
    let fake = Fake { account: None, ..Fake::default() };
    assert_eq!(refusal(Kind::User, fake, "42 0 1000 1"), "newuidmap: Cannot determine your user name.\n");
}

#[test]
fn a_group_map_of_the_own_group_alone_bars_setgroups() {
    let map = file("gid_map", "0 1000 1\n");
    assert_eq!(granted(Kind::Group, "42 0 1000 1"), [file("setgroups", "deny"), map.clone()]);
    let both = "42 0 1000 1 1 100000 5";
    assert_eq!(granted(Kind::Group, both), [file("gid_map", "0 1000 1\n1 100000 5\n")]);
    let denied = || Fake { setgroups: Some("deny\n"), ..Fake::default() };
    assert_eq!(call(Kind::Group, denied(), "42 0 1000 1").2, [map]);
    // Without the file there is no telling, so the map is refused.
    let fake = Fake { setgroups: None, ..Fake::default() };
    let expected = "newgidmap: couldn't open process setgroups: No such file or directory\n";
    assert_eq!(refusal(Kind::Group, fake, "42 0 1000 1"), expected);
}

#[test]
fn a_file_or_a_write_that_fails_is_an_error() {
    // The reference says nothing when the file is missing.
    let missing = || Fake { ranges: None, ..Fake::default() };
    let expected = "newuidmap: cannot read /etc/subuid: No such file or directory\n";
    assert_eq!(refusal(Kind::User, missing(), "42 0 100000 1"), expected);
    // The caller's own ID needs no file.
    assert_eq!(call(Kind::User, missing(), "42 0 1000 1").0, 0);
    let fake = Fake { refuse: Some(1), ..Fake::default() };
    let expected = "newuidmap: write to uid_map failed: Operation not permitted\n";
    assert_eq!(refusal(Kind::User, fake, "42 0 1000 1"), expected);
}

#[test]
fn malformed_command_lines_print_the_usage() {
    let usage = |args: &str| refusal(Kind::User, Fake::default(), args);
    // The target names a number under /proc and nothing else. The reference
    // takes a PID without ranges and does nothing.
    for args in ["", "0 0 1000 1", "-1 0 1000 1", "+42 0 1000 1", "self 0 1000 1", "../42 0 1000 1", "42/ 0 1000 1", "042x 0 1000 1", "99999999999 0 1000 1", "fd:0 0 1000 1", "42", "42 0 1x 1", "42 a b c"] {
        assert_eq!(usage(args), USAGE, "{args}");
    }
    let counts = |sets, args| format!("newuidmap: ranges: {sets} is wrong for argc: {args}\n{USAGE}");
    assert_eq!(usage("42 0 100000"), counts(1, 2));
    assert_eq!(usage("42 0 100000 1 2"), counts(2, 4));
    for args in ["42 0 100000 0", "42 0 100000 4294967295", "42 0 4294967295 1", "42 4294967290 100000 10", "42 0 -1 1", "42 0 18446744073709551617 1", "42 0 18446744073709551615 1"] {
        assert_eq!(usage(args), format!("newuidmap: subuid overflow detected.\n{USAGE}"), "{args}");
    }
    let gone = "newuidmap: Could not open proc directory for target 43: No such file or directory\n";
    assert_eq!(usage("43 0 1000 1"), format!("{gone}{USAGE}"));
}

#[test]
fn help_and_version_need_no_process() {
    let text = |arg: &str| {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(run(Kind::Group, "0.1.0", &[arg.into()], &mut Fake::default(), &mut out, &mut err), 0);
        assert!(err.is_empty());
        String::from_utf8(out).unwrap()
    };
    assert_eq!(text("--version").lines().next(), Some("newgidmap (Wonderland) 0.1.0"));
    assert!(text("--help").starts_with("Usage: newgidmap PID GID LOWERGID COUNT"));
}

/// The handle itself, on this very process.
#[cfg(target_os = "linux")]
#[test]
fn a_process_handle_reads_its_own_process() {
    let process = Process::open(std::process::id()).unwrap();
    let ids = Running.caller().unwrap();
    assert_eq!(process.owner().unwrap(), ids);
    let policy = process.setgroups().unwrap();
    assert!(matches!(policy.trim_ascii_end(), b"allow" | b"deny"));
    // A closed process keeps its handle, and the files under it are gone.
    let mut child = std::process::Command::new("sleep").arg("60").spawn().unwrap();
    let handle = Process::open(child.id()).unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(handle.setgroups().is_err());
    assert!(handle.write("uid_map", b"0 0 1\n").is_err());
}
