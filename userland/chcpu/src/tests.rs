//! The suite drives chcpu over fixture trees as root; these run the same
//! trees unprivileged, and check what each change writes.
use super::*;

/// A sysfs tree, removed when dropped.
struct Tree(PathBuf);

impl Tree {
    /// A file under `devices/system/cpu` for each `(path, text)`.
    fn new(name: &str, files: &[(&str, &str)]) -> Self {
        let root = std::env::temp_dir().join(format!("chcpu-{name}-{}", std::process::id()));
        for (path, text) in files {
            let path = root.join(CPU).join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        Tree(root)
    }

    fn text(&self, path: &str) -> String {
        fs::read_to_string(self.0.join(CPU).join(path)).unwrap()
    }

    fn go(&self, line: &str) -> (u8, String, String) {
        let args: Vec<OsString> = line.split(' ').map(Into::into).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let status = run(&args, &self.0, &mut out, &mut err);
        (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn each_cpu_is_set_and_reported() {
    let tree = Tree::new("set", &[("cpu0/x", ""), ("cpu1/online", "1\n"), ("cpu2/online", "0\n")]);
    let (status, out, err) = tree.go("-d 0-3");
    assert_eq!(status, 64);
    assert_eq!(out, "CPU 1 disabled\nCPU 2 is already disabled\n");
    assert_eq!(err, "chcpu: CPU 0 is not hot pluggable\nchcpu: CPU 3 does not exist\n");
    assert_eq!((tree.text("cpu1/online"), tree.text("cpu2/online")), ("0\n".into(), "0\n".into()));
    assert_eq!(tree.go("--enable 1,2"), (0, "CPU 1 enabled\nCPU 2 enabled\n".into(), String::new()));
    assert_eq!(tree.text("cpu2/online"), "1\n");
}

#[test]
fn a_joined_value_is_taken() {
    // The reference reads the option's own word as the list and refuses it.
    let tree = Tree::new("joined", &[("cpu1/online", "1\n")]);
    assert_eq!(tree.go("-d1").1, "CPU 1 disabled\n");
    assert_eq!(tree.go("--enable=1").1, "CPU 1 enabled\n");
}

#[test]
fn configure_dispatch_and_rescan_use_their_files() {
    let files = [("cpu1/configure", "0\n"), ("dispatching", "0\n"), ("rescan", "")];
    let tree = Tree::new("other", &files);
    assert_eq!(tree.go("-c 1").1, "CPU 1 configured\n");
    assert_eq!(tree.go("-c 1").1, "CPU 1 is already configured\n");
    assert_eq!(tree.go("-g 1").1, "CPU 1 deconfigured\n");
    assert_eq!(tree.go("-p vertical").1, "Successfully set vertical dispatching mode\n");
    assert_eq!(tree.go("-r").1, "Triggered rescan of CPUs\n");
    assert_eq!((tree.text("cpu1/configure"), tree.text("dispatching"), tree.text("rescan")), ("0\n".into(), "1\n".into(), "1".into()));
    let tree = Tree::new("plain", &[("cpu0/x", "")]);
    assert_eq!(tree.go("-c 0"), (64, String::new(), "chcpu: CPU 0 is not configurable\n".into()));
    assert_eq!(tree.go("-r"), (1, String::new(), "chcpu: This system does not support rescanning of CPUs\n".into()));
}

#[test]
fn a_refused_write_names_the_reason() {
    // A directory cannot be written, whoever asks.
    let tree = Tree::new("refused", &[("cpu1/online/x", ""), ("cpu1/configure", "0\n"), ("cpu2/online/x", "")]);
    let (status, _, err) = tree.go("-e 1,2");
    assert_eq!(status, 64);
    assert_eq!(
        err,
        "chcpu: CPU 1 enable failed (CPU is deconfigured): Is a directory\n\
         chcpu: CPU 2 enable failed: Is a directory\n"
    );
}

#[test]
fn help_and_version() {
    let tree = Tree::new("help", &[]);
    assert!(tree.go("-h").1.starts_with("Usage: chcpu"));
    assert_eq!(tree.go("--version").1, concat!("chcpu (Wonderland) ", env!("CARGO_PKG_VERSION"), "\n"));
}
