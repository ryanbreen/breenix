//! No test stops an area of the host: a closure stands in for swapoff(2), and
//! a directory for the system's root. The texts and statuses are util-linux
//! 2.41.5's, observed in the pinned image with a seccomp filter that answers
//! the call, but where a comment says otherwise.
use super::*;
use bu_swap::{label, Header, MAGIC};

/// A root with two files in use and one other that fstab lists.
struct Root(PathBuf);

impl Root {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("swapoff-{}-{name}", std::process::id()));
        for dir in ["proc", "etc", "tmp"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let root = Self(fs::canonicalize(root).unwrap());
        for (n, file) in ["one", "two"].into_iter().enumerate() {
            let header = Header { last_page: 9, uuid: [n as u8 + 1; 16], label: label(file.as_bytes()).0, big_endian: false };
            fs::write(root.0.join("tmp").join(file), [vec![0; 1024], header.page(4096)].concat()).unwrap();
        }
        let tmp = root.0.join("tmp").display().to_string();
        root.write("proc/swaps", &format!("Filename Type Size Used Priority\n{tmp}/one file 36 0 -2\n{tmp}/two file 36 0 -3\n"));
        root.write("etc/fstab", &format!("bad\n{tmp}/one none swap sw 0 0\n{tmp}/three none swap noauto 0 0\n/dev/x / ext4 rw 0 0\n"));
        root
    }
    fn write(&self, name: &str, text: &str) {
        fs::write(self.0.join(name), text).unwrap();
    }
    /// The status, the output, and the errors, with the directory of the areas
    /// left out. `refuse` gives the error for an area by its name.
    fn call(&self, args: &[&str], refuse: impl Fn(&str) -> Option<i32>) -> (u8, String, String) {
        let tmp = format!("{}/tmp/", self.0.display());
        let args: Vec<OsString> = args.iter().map(|arg| arg.replace("TMP/", &tmp).into()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut disable = |path: &Path| match refuse(path.file_name().unwrap().to_str().unwrap()) {
            Some(code) => Err(io::Error::from_raw_os_error(code)),
            None => Ok(()),
        };
        let status = run(&args, &self.0, &mut disable, &mut out, &mut err);
        let text = |bytes| String::from_utf8(bytes).unwrap().replace(&tmp, "");
        (status, text(out), text(err))
    }
}
impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn done(_: &str) -> Option<i32> {
    None
}

#[test]
fn all_stops_the_areas_in_use_last_first_and_then_fstabs() {
    let root = Root::new("all");
    assert_eq!(root.call(&["-av"], done), (0, "swapoff two\nswapoff one\nswapoff three\n".into(), String::new()));
    // Not in use, or not there, is no failure of an fstab entry.
    let absent = |name: &str| (name == "three").then_some(EINVAL);
    assert_eq!(root.call(&["-a"], absent), (0, String::new(), String::new()));
    // A command of its own for each area that remains.
    let busy = |name: &str| (name == "two").then_some(ENOMEM);
    let error = "swapoff: two: swapoff failed: Cannot allocate memory\n";
    assert_eq!(root.call(&["-a"], busy), (SOME_FAILED, String::new(), error.into()));
    assert_eq!(root.call(&["-a"], |_| Some(ENOMEM)).0, ALL_FAILED);
    let (status, out, err) = root.call(&["-a", "-v", "TMP/four"], |name| (name == "four").then_some(EINVAL));
    assert_eq!((status, err.as_str()), (FAILED, "swapoff: four: swapoff failed: Invalid argument\n"));
    assert!(out.starts_with("swapoff four\nswapoff two\n"));
}

#[test]
fn all_stops_each_area_by_the_exact_name_in_the_list() {
    let root = Root::new("exact");
    let tmp = root.0.join("tmp").display().to_string();
    root.write("proc/swaps", &format!("Filename Type Size Used Priority\n{tmp}/two\\040(deleted) file 36 0 -2\n"));
    root.write("etc/fstab", "");
    // The call gets the name in the list, and not that of the other file. The
    // reference drops the end of the name.
    let refuse = |name: &str| (name != "two (deleted)").then_some(EINVAL);
    assert_eq!(root.call(&["-av"], refuse), (0, "swapoff two (deleted)\n".into(), String::new()));
}

#[test]
fn a_kernel_without_the_call_is_reported() {
    // Breenix without swap support has no /proc/swaps and answers ENOSYS. The
    // reference is silent here, and exits 0.
    let root = Root::new("nosys");
    fs::remove_file(root.0.join("proc/swaps")).unwrap();
    let nosys = if cfg!(any(target_os = "macos", target_os = "freebsd")) { 78 } else { 38 };
    let (status, _, err) = root.call(&["-a"], |_| Some(nosys));
    assert_eq!(status, ALL_FAILED);
    assert_eq!(
        err,
        "swapoff: one: swapoff failed: Function not implemented\nswapoff: three: swapoff failed: Function not implemented\n"
    );
    assert_eq!(root.call(&["TMP/one"], |_| Some(nosys)).0, FAILED);
}

#[test]
fn statuses_tell_the_failures_apart() {
    let root = Root::new("status");
    assert_eq!(root.call(&["TMP/one", "TMP/two"], |_| Some(ENOMEM)).0, NO_MEMORY);
    assert_eq!(root.call(&["TMP/one", "TMP/two"], |name| Some(if name == "one" { ENOMEM } else { EINVAL })).0, NO_MEMORY | FAILED);
    // The first refusal for want of privilege ends the command.
    let expected = (USAGE, "swapoff one\n".into(), "swapoff: Not superuser.\n".into());
    assert_eq!(root.call(&["-v", "TMP/one", "TMP/two"], |_| Some(EPERM)), expected);
}

#[test]
fn tags_find_files_in_use_by_their_headers() {
    let root = Root::new("tags");
    assert_eq!(root.call(&["-v", "-L", "one"], done).1, "swapoff one\n");
    assert_eq!(root.call(&["-v", "UUID=02020202-0202-0202-0202-020202020202"], done).1, "swapoff UUID=02020202-0202-0202-0202-020202020202\n");
    assert_eq!(root.call(&["LABEL=two"], |name| (name == "two").then_some(EINVAL)).2, "swapoff: LABEL=two: swapoff failed: Invalid argument\n");
    let missing = |name: &str| format!("swapoff: cannot find the device for {name}\n");
    assert_eq!(root.call(&["-L", "three"], done), (NOT_FOUND, String::new(), missing("three")));
    assert_eq!(root.call(&["LABEL=three"], done), (NOT_FOUND, String::new(), missing("LABEL=three")));
    // An empty label names no area, not each area without one.
    let blank = [vec![0; 1024], vec![0; 3062], MAGIC.to_vec()].concat();
    fs::write(root.0.join("tmp/one"), blank).unwrap();
    assert_eq!(root.call(&["-L", ""], done).0, NOT_FOUND);
    // A file whose name is gone is reported, and the search goes on.
    fs::remove_file(root.0.join("tmp/two")).unwrap();
    let (status, _, err) = root.call(&["-L", "three"], done);
    assert_eq!((status, err), (NOT_FOUND, format!("swapoff: two: unable to probe device: No such file or directory\n{}", missing("three"))));
}

#[test]
fn usage_help_and_version() {
    let root = Root::new("usage");
    let usage = |reason: &str| (USAGE, String::new(), format!("swapoff: {reason}\nTry 'swapoff --help' for more information.\n"));
    assert_eq!(root.call(&[], done), usage("bad usage"));
    assert_eq!(root.call(&["-v"], done), usage("bad usage"));
    assert_eq!(root.call(&["-e"], done), usage("invalid option -- 'e'"));
    let version = format!("swapoff (Wonderland) {}", env!("CARGO_PKG_VERSION"));
    assert_eq!(root.call(&["-V"], done).1.lines().next(), Some(version.as_str()));
    assert!(root.call(&["--help"], done).1.starts_with("Usage: swapoff"));
}
