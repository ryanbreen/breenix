//! The suite runs where files keep no ACL. These cover edits of ACLs that
//! files keep, with results the reference (acl 2.3.2) printed on a filesystem
//! that keeps them, and the usage, help, and version output.
use super::*;
use bu_acl::{Entry, GROUP, USER};

fn acl(entries: &[(u16, u32, u16)]) -> Acl {
    let mut acl = Acl(entries.iter().map(|&(t, i, p)| Entry::new(t, i, p)).collect());
    acl.sort();
    acl
}

fn spec(text: &str, with_perms: bool) -> Vec<SpecEntry> {
    parse_spec(text.as_bytes(), with_perms, true).unwrap()
}

/// setfacl --test's form of an edit's result.
fn result(access: &Acl, default: &Acl, directory: bool, commands: &[Command], flags: &Flags) -> String {
    let (a, d) = edit(access, default, directory, commands, flags);
    let text = |changed: bool, acl: &Acl, prefix| if changed { short_text(acl, prefix, true) } else { "*".to_owned() };
    format!("{},{}", text(&a != access, &a, ""), text(&d != default, &d, "d:"))
}

/// f after `setfacl -m u:4321:rw,g:4322:x f` and `setfacl -m m::r f`.
fn masked_file() -> Acl {
    acl(&[(USER_OBJ, 0, 6), (USER, 4321, 6), (GROUP_OBJ, 0, 4), (GROUP, 4322, 1), (MASK, 0, 4), (OTHER, 0, 0)])
}

/// d after `setfacl -m d:u:4321:rx,g:4323:w d`.
fn directory() -> (Acl, Acl) {
    (
        acl(&[(USER_OBJ, 0, 7), (GROUP_OBJ, 0, 5), (GROUP, 4323, 2), (MASK, 0, 7), (OTHER, 0, 5)]),
        acl(&[(USER_OBJ, 0, 7), (USER, 4321, 5), (GROUP_OBJ, 0, 5), (MASK, 0, 5), (OTHER, 0, 5)]),
    )
}

#[test]
fn edits_recalculate_the_mask() {
    let flags = Flags::default();
    let none = Acl::default();
    let f = masked_file();
    assert_eq!(
        result(&f, &none, false, &[Command::Modify(spec("u:4324:r", true))], &flags),
        "u::rw-,u:4321:rw-,u:4324:r--,g::r--,g:4322:--x,m::rwx,o::---,*"
    );
    assert_eq!(
        result(&f, &none, false, &[Command::Remove(spec("u:4321", false))], &flags),
        "u::rw-,g::r--,g:4322:--x,m::r-x,o::---,*"
    );
    // With no named entry left, the mask stays and follows the owning group.
    assert_eq!(
        result(&f, &none, false, &[Command::Remove(spec("u:4321,g:4322", false))], &flags),
        "u::rw-,g::r--,m::r--,o::---,*"
    );
    assert_eq!(result(&f, &none, false, &[Command::RemoveAll], &flags), "u::rw-,g::r--,o::---,*");
    assert_eq!(
        result(&f, &none, false, &[Command::Modify(spec("u:4324:X", true))], &flags),
        "u::rw-,u:4321:rw-,u:4324:--x,g::r--,g:4322:--x,m::rwx,o::---,*"
    );
}

#[test]
fn default_acls_take_the_base_entries() {
    let flags = Flags::default();
    let (access, default) = directory();
    assert_eq!(result(&access, &default, true, &[Command::RemoveDefault], &flags), "*,");
    let plain = Acl::from_mode(0o755);
    assert_eq!(
        result(&plain, &Acl::default(), true, &[Command::Modify(spec("d:u:4321:rx,g:4323:w", true))], &flags),
        "u::rwx,g::r-x,g:4323:-w-,m::rwx,o::r-x,d:u::rwx,d:u:4321:r-x,d:g::r-x,d:m::r-x,d:o::r-x"
    );
    let file = Acl::from_mode(0o640);
    assert_eq!(
        result(&file, &Acl::default(), false, &[Command::Set(spec("u::rw,g::r,o::r,d:u::r", true))], &flags),
        "u::rw-,g::r--,o::r--,d:u::r--,d:g::r--,d:o::r--"
    );
}

#[test]
fn a_given_mask_stays_unless_asked() {
    let file = Acl::from_mode(0o640);
    let none = Acl::default();
    let modify = [Command::Modify(spec("u:4321:rwx,m::r", true))];
    assert_eq!(result(&file, &none, false, &modify, &Flags::default()), "u::rw-,u:4321:rwx,g::r--,m::r--,o::---,*");
    let force = Flags { force_mask: true, ..Flags::default() };
    assert_eq!(result(&file, &none, false, &modify, &force), "u::rw-,u:4321:rwx,g::r--,m::rwx,o::---,*");
    let no_mask = Flags { no_mask: true, ..Flags::default() };
    let g = Acl::from_mode(0o755);
    assert_eq!(
        result(&g, &none, false, &[Command::Modify(spec("u:5:rwx", true))], &no_mask),
        "u::rwx,u:5:rwx,g::r-x,m::r-x,o::r-x,*"
    );
    // Removing the mask names it, so none comes back and the check fails.
    let (a, _) = edit(&masked_file(), &none, false, &[Command::Remove(spec("m::", false))], &Flags::default());
    assert_eq!(a.check(), Err((bu_acl::Problem::Missing, 4)));
}

fn call(args: &[&str]) -> (u8, String, String) {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, &mut Io { input: &mut &b""[..], out: &mut out, err: &mut err });
    (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

#[test]
fn usage_errors() {
    // bcapture leaves usage text to be written by hand; these are as the
    // reference wrote them, with no word about the option.
    let usage = "Usage: setfacl [-bkndRLP] { -m|-M|-x|-X ... } file ...\nTry `setfacl --help' for more information.\n";
    for args in [&[][..], &["-m"], &["f"], &["--test"], &["-m", "u:4321:r"], &["--bogus"], &["-q"], &["--test", "--set"]] {
        assert_eq!(call(args), (2, String::new(), usage.to_owned()), "{args:?}");
    }
}

#[test]
fn help_and_version() {
    let (status, out, _) = call(&["--help"]);
    assert_eq!(status, 0);
    assert!(out.starts_with("setfacl (Wonderland) "));
    assert!(out.contains("      --test              test mode (ACLs are not modified)\n"));
    for spelling in ["-v", "--version"] {
        let (status, out, _) = call(&[spelling]);
        assert_eq!(status, 0);
        assert!(out.starts_with("setfacl (Wonderland) "), "{spelling}");
    }
}

/// A scratch directory, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("setfacl-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        // -P follows no link anywhere in a path, and macOS keeps its
        // temporary directory under one.
        let dir = fs::canonicalize(&dir).unwrap();
        // The backups below name files by this path unescaped.
        assert!(dir.as_os_str().as_bytes().iter().all(|&b| b > b' ' && b != b'\\'), "{dir:?}");
        Scratch(dir)
    }
    fn file(&self, name: &str, mode: u32) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, b"").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    }
    fn path(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().to_owned()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().mode() & 0o7777
}

#[test]
fn writes_the_bits_can_hold_change_the_mode() {
    // The suite's set-minimal and modify-minimal cases record only a silent
    // success; these check what they write.
    let s = Scratch::new("write");
    let g = s.file("g", 0o755);
    let f = s.file("f", 0o640);
    assert_eq!(call(&["--set", "u::r,g::-,o::-", &s.path("g")]), (0, String::new(), String::new()));
    assert_eq!(mode(&g), 0o400);
    assert_eq!(call(&["-m", "u::rwx,g::rwx,o::rwx", &s.path("f")]), (0, String::new(), String::new()));
    assert_eq!(mode(&f), 0o777);
}

enum Node {
    Dir(u32),
    File(u32),
    Link(&'static str),
}
use Node::{Dir, File, Link};

/// What a restore does to the tree. Every file it does not name keeps its
/// mode.
#[derive(Clone, Copy)]
enum Outcome {
    /// Status 0, and nothing changed.
    Passed,
    /// This file gets this mode.
    Set(&'static str, u32),
    /// The same where files keep ACLs, and the ACLs are stored; elsewhere
    /// the block is refused and nothing changes.
    Stored(&'static str, u32),
    /// Status 1 with this message, and nothing changed.
    Refused(&'static str),
}
use Outcome::{Passed, Refused, Set, Stored};

struct Case {
    tree: &'static [(&'static str, Node)],
    /// The block's name, below the scratch directory, and its lines.
    name: &'static str,
    lines: &'static str,
    /// The ACLs --test prints for the block's file; empty when the file is
    /// refused before its ACLs are read, with the message the restore has.
    proposed: &'static str,
    plain: Outcome,
    physical: Outcome,
}

/// The mode of each node, links apart.
fn modes(root: &Path, tree: &[(&'static str, Node)]) -> Vec<(&'static str, u32)> {
    let kept = tree.iter().filter(|(_, node)| !matches!(node, Link(_)));
    kept.map(|(name, _)| (*name, mode(&root.join(name)))).collect()
}

#[test]
fn restores() {
    // The unreadable file: only Linux's handle needs no read permission.
    const UNREADABLE: Outcome = if cfg!(target_os = "linux") { Set("f", 0o640) } else { Refused("Permission denied") };
    const PLAIN: &str = "user::rw-\ngroup::r--\nother::---\n";
    const PROPOSED: &str = "u::rw-,g::r--,o::---,*";
    let cases = [
        // A link: followed as an operand is, and passed over with -P.
        Case { tree: &[("f", File(0o600)), ("link", Link("f"))], name: "link", lines: PLAIN, proposed: PROPOSED, plain: Set("f", 0o640), physical: Passed },
        // A saved directory replaced by a link to another.
        Case {
            tree: &[("other", Dir(0o755)), ("other/f", File(0o600)), ("saved", Link("other"))],
            name: "saved/f",
            lines: PLAIN,
            proposed: PROPOSED,
            plain: Set("other/f", 0o640),
            physical: Passed,
        },
        Case {
            tree: &[("d", Dir(0o755)), ("d/f", File(0o600))],
            name: "d/./f",
            lines: PLAIN,
            proposed: PROPOSED,
            plain: Set("d/f", 0o640),
            physical: Set("d/f", 0o640),
        },
        // getfacl writes `f ` as `f\040`; the block is not f's.
        Case {
            tree: &[("f", File(0o600)), ("f ", File(0o600))],
            name: "f\\040",
            lines: PLAIN,
            proposed: PROPOSED,
            plain: Set("f ", 0o640),
            physical: Set("f ", 0o640),
        },
        // A mask that grants more than the owning group: the mode's group
        // bits show it, so a refused ACL must leave the mode, and the
        // special bits, alone.
        Case {
            tree: &[("f", File(0o600))],
            name: "f",
            lines: "# flags: s--\nuser::rw-\nuser:4321:r--\ngroup::---\nmask::r--\nother::---\n",
            proposed: "u::rw-,u:4321:r--,g::---,m::r--,o::---,*",
            plain: Stored("f", 0o4640),
            physical: Stored("f", 0o4640),
        },
        // An access ACL the mode can hold beside a default ACL.
        Case {
            tree: &[("d", Dir(0o700))],
            name: "d",
            lines: "user::rwx\ngroup::r-x\nother::---\ndefault:user::rwx\ndefault:group::r-x\ndefault:other::---\n",
            proposed: "u::rwx,g::r-x,o::---,d:u::rwx,d:g::r-x,d:o::---",
            plain: Stored("d", 0o750),
            physical: Stored("d", 0o750),
        },
        // The access ACL takes away the owner's search permission, so
        // `d/.` cannot be looked up again.
        Case {
            tree: &[("d", Dir(0o700))],
            name: "d/.",
            lines: "user::rw-\ngroup::r-x\nother::---\ndefault:user::rwx\ndefault:group::r-x\ndefault:other::---\n",
            proposed: "u::rw-,g::r-x,o::---,d:u::rwx,d:g::r-x,d:o::---",
            plain: Stored("d", 0o650),
            physical: Stored("d", 0o650),
        },
        // A saved directory replaced by a regular file.
        Case {
            tree: &[("f", File(0o600))],
            name: "f/",
            lines: "user::rwx\ngroup::r-x\nother::r-x\n",
            proposed: "",
            plain: Refused("Not a directory"),
            physical: Refused("Not a directory"),
        },
        Case {
            tree: &[("f", File(0o600))],
            name: "f/.",
            lines: "user::rwx\ngroup::r-x\nother::r-x\n",
            proposed: "",
            plain: Refused("Not a directory"),
            physical: Refused("Not a directory"),
        },
        Case {
            tree: &[("d", Dir(0o700))],
            name: "d/",
            lines: "user::rwx\ngroup::r-x\nother::r-x\n",
            proposed: "u::rwx,g::r-x,o::r-x,*",
            plain: Set("d", 0o755),
            physical: Set("d", 0o755),
        },
        Case {
            tree: &[("f", File(0o600))],
            name: "f",
            lines: "user::rw-\ngroup::r--\nother::---\ndefault:user::rwx\ndefault:group::r-x\ndefault:other::---\n",
            proposed: "u::rw-,g::r--,o::---,d:u::rwx,d:g::r-x,d:o::---",
            plain: Refused("Only directories can have default ACLs"),
            physical: Refused("Only directories can have default ACLs"),
        },
        Case { tree: &[("f", File(0o000))], name: "f", lines: PLAIN, proposed: if cfg!(target_os = "linux") { PROPOSED } else { "" }, plain: UNREADABLE, physical: UNREADABLE },
    ];
    for (n, case) in cases.iter().enumerate() {
        for (options, outcome) in [(&[][..], case.plain), (&["-P"], case.physical), (&["--test"], case.plain), (&["--test", "-P"], case.physical)] {
            let what = format!("case {n}, block {:?}, {options:?}", case.name);
            let test = options.contains(&"--test");
            let s = Scratch::new(&format!("restore-{n}-{}", options.concat()));
            let probe = s.file("probe", 0o600);
            let keeps = bu_sys::acl::set(&probe, false, true, &masked_file().encode()).is_ok();
            for (name, node) in case.tree {
                match node {
                    Dir(mode) => {
                        fs::create_dir(s.0.join(name)).unwrap();
                        fs::set_permissions(s.0.join(name), fs::Permissions::from_mode(*mode)).unwrap();
                    }
                    File(mode) => drop(s.file(name, *mode)),
                    Link(target) => std::os::unix::fs::symlink(s.0.join(target), s.0.join(name)).unwrap(),
                }
            }
            let block = format!("# file: {}/{}\n{}", s.path(""), case.name, case.lines).replace("//", "/");
            fs::write(s.0.join("backup"), block).unwrap();
            let mut expected = modes(&s.0, case.tree);
            let restore = format!("--restore={}", s.path("backup"));
            let (status, out, err) = call(&[options, &[restore.as_str()]].concat());
            let file = format!("{}/{}", s.path("").trim_end_matches('/'), case.name.replace("\\040", " "));
            let (outcome, proposal) = match outcome {
                Passed => (Passed, String::new()),
                _ if test && !case.proposed.is_empty() => (Passed, format!("{file}: {}\n", case.proposed)),
                Stored(..) if !keeps => (Refused("Operation not supported"), String::new()),
                other => (other, String::new()),
            };
            assert_eq!(out, proposal, "{what}");
            match outcome {
                Refused(message) => assert_eq!((status, err), (1, format!("setfacl: {file}: {message}\n")), "{what}"),
                _ => assert_eq!((status, err.as_str()), (0, ""), "{what}"),
            }
            if let Set(name, mode) | Stored(name, mode) = outcome {
                expected.iter_mut().find(|(n, _)| *n == name).unwrap().1 = mode;
            }
            if let Stored(name, _) = outcome {
                for (default, entry) in [(false, "\nmask::"), (true, "\ndefault:")] {
                    let stored = bu_sys::acl::get(&s.0.join(name), default, true).unwrap();
                    assert_eq!(stored.is_some(), case.lines.contains(entry), "{what}");
                }
            }
            assert_eq!(modes(&s.0, case.tree), expected, "{what}");
        }
    }
}

/// A directory on a filesystem that keeps ACLs, whose changes fail from one
/// of them on, for as many as `failures` says.
struct Fake {
    state: std::cell::RefCell<State>,
    changes: std::cell::Cell<usize>,
    fail_at: usize,
    failures: usize,
}

#[derive(Clone, Debug, PartialEq)]
struct State {
    status: Status,
    access: Option<Vec<u8>>,
    default: Option<Vec<u8>>,
}

impl Fake {
    fn change(&self, f: impl FnOnce(&mut State)) -> io::Result<()> {
        let n = self.changes.replace(self.changes.get() + 1);
        if n >= self.fail_at && n - self.fail_at < self.failures {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        f(&mut self.state.borrow_mut());
        Ok(())
    }
}

impl Target for Fake {
    fn status(&self) -> io::Result<Status> {
        Ok(self.state.borrow().status)
    }
    fn get(&self, default: bool) -> io::Result<Option<Vec<u8>>> {
        let state = self.state.borrow();
        Ok(if default { state.default.clone() } else { state.access.clone() })
    }
    fn set(&self, default: bool, value: &[u8]) -> io::Result<()> {
        self.change(|s| {
            if default {
                s.default = Some(value.to_vec());
            } else {
                // The mode shows a stored ACL's mask as its group bits.
                s.status.mode = (s.status.mode & 0o7000) | Acl::decode(value).unwrap().mode_bits();
                s.access = Some(value.to_vec());
            }
        })
    }
    fn remove(&self, default: bool) -> io::Result<()> {
        self.change(|s| *(if default { &mut s.default } else { &mut s.access }) = None)
    }
    fn chown(&self, uid: Option<u32>, gid: Option<u32>) -> io::Result<()> {
        self.change(|s| {
            s.status.uid = uid.unwrap_or(s.status.uid);
            s.status.gid = gid.unwrap_or(s.status.gid);
            s.status.mode &= 0o1777;
        })
    }
    fn set_mode(&self, mode: u32) -> io::Result<()> {
        self.change(|s| {
            s.status.mode = mode;
            if let Some(bytes) = &mut s.access {
                let mut acl = Acl::decode(bytes).unwrap();
                let bits = |shift: u32| ((mode >> shift) & 7) as u16;
                acl.put(USER_OBJ, 0, bits(6));
                acl.put(MASK, 0, bits(3));
                acl.put(OTHER, 0, bits(0));
                *bytes = acl.encode();
            }
        })
    }
}

#[test]
fn a_failed_restore_puts_everything_back() {
    // Each change of each restore fails in turn: alone, when everything
    // must be as it was, and with every change after it, when whatever is
    // not as it was must be reported.
    let extended = directory().0;
    let plain = "user::rw-\ngroup::---\nother::---\n";
    let named = "user::rw-\nuser:4321:r--\ngroup::---\nmask::r--\nother::---\n";
    let default = "default:user::rwx\ndefault:group::r-x\ndefault:other::---\n";
    for (stored, had_default) in [(false, false), (true, false), (false, true), (true, true)] {
        let start = State {
            status: Status { mode: if stored { 0o6775 } else { 0o6750 }, uid: 1, gid: 1, directory: true },
            access: stored.then(|| extended.encode()),
            default: had_default.then(|| extended.encode()),
        };
        for (access, default) in [(plain, ""), (plain, default), (named, ""), (named, default)] {
            let mut entries = Vec::new();
            for line in access.lines().chain(default.lines()) {
                entries.extend(spec(line, true));
            }
            let block = Block { path: "d".into(), owner: Some(b"2".to_vec()), group: Some(b"3".to_vec()), flags: 0o1000, entries };
            let attempt = |fail_at: usize, failures: usize| {
                let fake = Fake { state: start.clone().into(), changes: 0.into(), fail_at, failures };
                let (mut out, mut err) = (Vec::new(), Vec::new());
                let mut io = Io { input: &mut &b""[..], out: &mut out, err: &mut err };
                let mut run = Run { io: &mut io, flags: Flags::default(), status: 0 };
                run.restore_to(&fake, &block);
                let status = run.status;
                (status, String::from_utf8(err).unwrap(), fake.state.into_inner(), fake.changes.get())
            };
            let (status, err, end, changes) = attempt(0, 0);
            assert_eq!((status, err.as_str()), (0, ""));
            assert_eq!((end.status.uid, end.status.gid), (2, 3));
            assert_eq!(end.status.mode, if access == plain { 0o1600 } else { 0o1640 });
            assert_eq!((end.access.is_some(), end.default.is_some()), (access == named, !default.is_empty()));
            for fail_at in 0..changes {
                let what = format!("{stored} {had_default} {access:?} {default:?} {fail_at}");
                let (status, err, end, _) = attempt(fail_at, 1);
                assert_eq!((status, err.as_str()), (1, "setfacl: d: Permission denied\n"), "{what}");
                assert_eq!(end, start, "{what}");

                let (status, err, end, _) = attempt(fail_at, usize::MAX);
                assert_eq!(status, 1, "{what}");
                let lost = |text: &str| err.contains(&format!("setfacl: d: Cannot put back the {text}"));
                assert_eq!(lost("owner 1 and group 1, or the special bits: Permission denied\n"), end.status.uid != 1, "{what}: {err}");
                let old = if had_default { format!("default ACL `{}'", entries_text(&extended)) } else { "absence of a default ACL".to_owned() };
                assert_eq!(lost(&old), end.default != start.default, "{what}: {err}");
                let old = if stored { extended.clone() } else { Acl::from_mode(0o750) };
                let kept = (end.status.mode, &end.access) == (start.status.mode, &start.access);
                assert_eq!(lost(&format!("access ACL `{}' and mode {:04o}: ", entries_text(&old), start.status.mode)), !kept, "{what}: {err}");
            }
        }
    }
}
