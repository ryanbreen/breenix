use super::*;
use std::collections::HashMap;

/// Contexts kept by path; a refused write models an unprivileged caller.
#[derive(Default)]
struct Fake {
    labels: HashMap<PathBuf, Vec<u8>>,
    refuse: bool,
}
impl Labels for Fake {
    fn get(&mut self, path: &Path, follow: bool) -> io::Result<Option<Vec<u8>>> {
        let path = if follow { fs::canonicalize(path)? } else { path.to_path_buf() };
        Ok(self.labels.get(&path).cloned())
    }
    fn set(&mut self, path: &Path, follow: bool, context: &[u8]) -> io::Result<()> {
        if self.refuse {
            return Err(io::Error::from_raw_os_error(1));
        }
        let path = if follow { fs::canonicalize(path)? } else { path.to_path_buf() };
        self.labels.insert(path, context.to_vec());
        Ok(())
    }
}

/// A private tree for one test: f, d/h, and link -> f.
struct Tree(PathBuf);
impl Tree {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("chcon-{name}-{}", std::process::id()));
        fs::create_dir_all(dir.join("d")).unwrap();
        fs::write(dir.join("f"), "x\n").unwrap();
        fs::write(dir.join("d/h"), "z\n").unwrap();
        std::os::unix::fs::symlink("f", dir.join("link")).unwrap();
        let dir = fs::canonicalize(dir).unwrap();
        Self(dir)
    }
    fn at(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn call(fake: &mut Fake, args: &[&OsStr]) -> (u8, String, String) {
    let args: Vec<OsString> = args.iter().map(|&a| a.to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, fake, &mut out, &mut err);
    (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

fn os(s: &str) -> &OsStr {
    OsStr::new(s)
}

#[test]
fn parts_replace_the_current_context() {
    let t = Tree::new("parts");
    let mut fake = Fake::default();
    fake.labels.insert(t.at("f"), b"system_u:object_r:etc_t:s0".to_vec());
    assert_eq!(call(&mut fake, &[os("-t"), os("bin_t"), t.at("f").as_os_str()]).0, 0);
    assert_eq!(fake.labels[&t.at("f")], b"system_u:object_r:bin_t:s0");
    assert_eq!(call(&mut fake, &[os("-u"), os("u2"), os("-r"), os("r2"), os("-l"), os("s0-s0:c1"), t.at("f").as_os_str()]).0, 0);
    assert_eq!(fake.labels[&t.at("f")], b"u2:r2:bin_t:s0-s0:c1");
    // A range keeps its colons, and a three-part context gains one.
    fake.labels.insert(t.at("f"), b"a:b:c".to_vec());
    assert_eq!(call(&mut fake, &[os("-l"), os("s0:c1"), t.at("f").as_os_str()]).0, 0);
    assert_eq!(fake.labels[&t.at("f")], b"a:b:c:s0:c1");
}

#[test]
fn bad_contexts_and_parts_are_refused() {
    let t = Tree::new("refused");
    let f = t.at("f");
    let mut fake = Fake::default();
    fake.labels.insert(f.clone(), b"weird".to_vec());
    let (status, _, err) = call(&mut fake, &[os("-t"), os("new_t"), f.as_os_str()]);
    assert_eq!(status, 1);
    assert!(err.starts_with("chcon: failed to create security context: "), "{err}");
    fake.labels.insert(f.clone(), b"a:b:c:d".to_vec());
    let (status, _, err) = call(&mut fake, &[os("-t"), os("x:y"), f.as_os_str()]);
    assert_eq!(status, 1);
    assert!(err.starts_with("chcon: failed to set type security context component to "), "{err}");
    assert_eq!(fake.labels[&f], b"a:b:c:d");
}

#[test]
fn a_reference_context_is_copied() {
    let t = Tree::new("reference");
    let mut fake = Fake::default();
    fake.labels.insert(t.at("f"), b"u:r:t:s0".to_vec());
    let reference = OsString::from(format!("--reference={}", t.at("f").display()));
    assert_eq!(call(&mut fake, &[&reference, t.at("d/h").as_os_str()]).0, 0);
    assert_eq!(fake.labels[&t.at("d/h")], b"u:r:t:s0");
}

#[test]
fn links_are_followed_unless_h() {
    let t = Tree::new("links");
    let mut fake = Fake::default();
    call(&mut fake, &[os("a:b:c:d"), t.at("link").as_os_str()]);
    assert!(fake.labels.contains_key(&t.at("f")));
    call(&mut fake, &[os("-h"), os("x:y:z"), t.at("link").as_os_str()]);
    assert_eq!(fake.labels[&t.at("link")], b"x:y:z");
    assert_eq!(fake.labels[&t.at("f")], b"a:b:c:d");
}

#[test]
fn trees_change_contents_first() {
    let t = Tree::new("tree");
    let mut fake = Fake::default();
    let (status, out, _) = call(&mut fake, &[os("-R"), os("-v"), os("a:b:c:d"), t.at("d").as_os_str()]);
    assert_eq!(status, 0);
    let d = t.at("d");
    assert_eq!(
        out,
        format!("changing security context of '{}/h'\nchanging security context of '{}'\n", d.display(), d.display())
    );
    // An unprivileged caller is refused; -P names entries by their own names.
    fake.refuse = true;
    let (_, _, err) = call(&mut fake, &[os("-R"), os("a:b:c:d"), t.at("d").as_os_str()]);
    assert!(err.starts_with("chcon: failed to change context of 'h' to "), "{err}");
}

#[test]
fn h_with_a_followed_walk_is_refused_before_any_change() {
    let t = Tree::new("walk-h");
    std::os::unix::fs::symlink("../f", t.at("d/sibling")).unwrap();
    for mode in ["-L", "-H"] {
        let mut fake = Fake::default();
        let (status, out, err) = call(&mut fake, &[os("-R"), os(mode), os("-h"), os("-v"), os("x:y:z"), t.at("d").as_os_str()]);
        assert_eq!((status, out.as_str(), err.as_str()), (1, "", "chcon: -R -h requires -P\n"));
        assert!(fake.labels.is_empty());
    }
}

#[test]
fn preserve_root_holds_below_the_operands() {
    let t = Tree::new("root-below");
    std::os::unix::fs::symlink("/", t.at("d/root")).unwrap();
    let mut fake = Fake::default();
    let (status, _, err) = call(&mut fake, &[os("--preserve-root"), os("-RL"), os("a:b:c:d"), t.at("d").as_os_str()]);
    assert_eq!(status, 1);
    let below = t.at("d/root");
    assert_eq!(
        err,
        format!(
            "chcon: it is dangerous to operate recursively on '{}' (same as '/')\n\
             chcon: use --no-preserve-root to override this failsafe\n",
            below.display()
        )
    );
    let mut changed: Vec<_> = fake.labels.into_keys().collect();
    changed.sort();
    assert_eq!(changed, [t.at("d"), t.at("d/h")]);
}

#[test]
fn preserve_root_checks_what_a_followed_change_reaches() {
    // -H enters no link below the operands, but its change still follows
    // one, so a link to '/' is refused rather than relabeling '/'.
    let t = Tree::new("root-h");
    std::os::unix::fs::symlink("/", t.at("d/root")).unwrap();
    let mut fake = Fake::default();
    let (status, out, err) =
        call(&mut fake, &[os("--preserve-root"), os("-RH"), os("-v"), os("x:y:z"), t.at("d").as_os_str()]);
    assert_eq!(status, 1);
    assert_eq!(
        err,
        "chcon: it is dangerous to operate recursively on 'root' (same as '/')\n\
         chcon: use --no-preserve-root to override this failsafe\n"
    );
    assert!(!out.contains("/root'"), "{out}");
    let mut changed: Vec<_> = fake.labels.into_keys().collect();
    changed.sort();
    assert_eq!(changed, [t.at("d"), t.at("d/h")]);
}

#[test]
fn a_link_back_up_the_tree_is_changed_but_not_entered() {
    let t = Tree::new("cycle");
    std::os::unix::fs::symlink(".", t.at("d/loop")).unwrap();
    let mut fake = Fake::default();
    let (status, out, err) = call(&mut fake, &[os("-RL"), os("-v"), os("a:b:c:d"), t.at("d").as_os_str()]);
    assert_eq!((status, err.as_str()), (0, ""));
    let mut lines: Vec<_> = out.lines().collect();
    lines.sort();
    let d = t.at("d").display().to_string();
    assert_eq!(
        lines,
        [
            format!("changing security context of '{d}'"),
            format!("changing security context of '{d}/h'"),
            format!("changing security context of '{d}/loop'"),
        ]
    );
}

#[test]
fn help_and_version() {
    let mut fake = Fake::default();
    let (status, out, _) = call(&mut fake, &[os("--help")]);
    assert_eq!(status, 0);
    assert!(out.starts_with("Usage: chcon [OPTION]... CONTEXT FILE...\n"));
    let (status, out, _) = call(&mut fake, &[os("--version")]);
    assert_eq!(status, 0);
    assert!(out.starts_with("chcon (Wonderland) "));
}

#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
#[test]
fn hosts_without_the_attribute_have_no_labels() {
    let t = Tree::new("host");
    let (status, _, err) = call(&mut Fake::default(), &[]);
    assert_eq!(status, 1);
    assert!(err.contains("missing operand"));
    let mut attributes = Attributes;
    assert_eq!(attributes.get(&t.at("f"), true).unwrap(), None);
    assert_eq!(attributes.get(&t.at("missing"), true).unwrap_err().kind(), io::ErrorKind::NotFound);
    assert_eq!(attributes.set(&t.at("f"), true, b"a:b:c:d").unwrap_err().raw_os_error(), Some(45));
}
