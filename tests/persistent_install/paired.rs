#![allow(dead_code)] // Pulls in the standalone installer, including its guest-only entry points.
#[path = "../../userspace/programs/src/persistent_install.rs"]
mod installer;

use std::{
    fs,
    os::unix::fs::{symlink, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "paired-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        for dir in [
            "bin",
            "sbin",
            "lib",
            "usr/lib/breenix",
            "home",
            ".breenix-incoming/objects",
        ] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        Self(root)
    }

    fn write(&self, path: &str, bytes: &[u8], mode: u32) {
        fs::write(self.0.join(path), bytes).unwrap();
        fs::set_permissions(self.0.join(path), fs::Permissions::from_mode(mode)).unwrap();
    }

    fn inventory(&self, rows: &[(&str, &str, u32, &str, &[u8])]) -> Vec<u8> {
        let rows: Vec<(&[u8], &str, u32, &[u8], &[u8])> = rows
            .iter()
            .map(|&(path, kind, mode, group, value)| {
                (path.as_bytes(), kind, mode, group.as_bytes(), value)
            })
            .collect();
        self.inventory_bytes(&rows)
    }

    /// Like `inventory`, with each path and group as raw bytes.
    fn inventory_bytes(&self, rows: &[(&[u8], &str, u32, &[u8], &[u8])]) -> Vec<u8> {
        let meta = fs::metadata(&self.0).unwrap();
        let mut rows = rows.to_vec();
        rows.sort_by_key(|row| row.0);
        rows.iter()
            .map(|(path, kind, mode, group, value)| {
                let (size, digest) = if *kind == "dir" {
                    (0, "-".into())
                } else {
                    let digest = installer::paired::digest(value);
                    self.write(&format!(".breenix-incoming/objects/{digest}"), value, 0o600);
                    (value.len(), digest)
                };
                let hex = |path: &[u8]| {
                    path.iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect::<String>()
                };
                let group = if *group == b"-" {
                    "-".into()
                } else {
                    hex(group)
                };
                format!(
                    "{}\t{kind}\t{mode:04o}\t{}\t{}\t{group}\t{size}\t123.000000000\t{digest}\n",
                    hex(path),
                    meta.uid(),
                    meta.gid()
                )
            })
            .collect::<String>()
            .into_bytes()
    }

    fn read(&self, path: &str) -> Vec<u8> {
        fs::read(self.0.join(path)).unwrap()
    }

    fn meta(&self, path: &str) -> fs::Metadata {
        fs::metadata(self.0.join(path)).unwrap()
    }

    /// Apply to a draft that selects no toolchain, beside an empty /opt/breenix/rust.
    fn apply(
        &self,
        id: &str,
        previous: &str,
        inventory: &[u8],
        checkpoint: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<String, String> {
        let rust = Fixture::new();
        installer::paired::apply_fixture(&self.0, &rust.0, id, previous, inventory, checkpoint)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

const ID: &str = "20261127T235000Z-metal";
const OLD: &str = "20261127T230000Z-metal";

#[test]
fn retires_replaced_btest_history_after_publication() {
    use bu_case::json::Json;

    let f = Fixture::new();
    fs::create_dir_all(f.0.join("var/lib/btest")).unwrap();
    fs::create_dir(f.0.join("usr/bin")).unwrap();
    let installed = "var/lib/btest/installed.json";
    let mut records = serde_json::json!({});
    for name in ["clear", "reset", "local"] {
        f.write(&format!("usr/bin/{name}"), b"installed", 0o755);
        records[name] = serde_json::json!([{
            "name": name, "path": format!("/usr/bin/{name}"), "commit": "a".repeat(40),
            "sha256": installer::paired::digest(b"installed"), "previousSha256": null,
            "digest": "c".repeat(64), "timeUnixMs": 123
        }]);
    }
    f.write(installed, records.to_string().as_bytes(), 0o600);
    let commit = "b".repeat(40);
    let image = serde_json::json!({
        "commit": commit, "packages": {"clear": "/usr/bin/clear", "reset": "/usr/bin/reset"}
    });
    let inventory = f.inventory(&[
        (
            "/usr/lib/breenix/userland.json",
            "reg",
            0o644,
            "-",
            image.to_string().as_bytes(),
        ),
        ("/usr/bin/clear", "reg", 0o755, "-", b"image"),
        ("/usr/bin/reset", "reg", 0o755, "-", b"installed"),
    ]);
    f.apply(ID, OLD, &inventory, &mut || Ok(())).unwrap();
    assert_eq!(f.read(installed), records.to_string().as_bytes());
    let token = "d".repeat(32);
    let manifest = format!(
        "BREENIX-FLASH 2\n{token}\n{commit}\n10000000\n{}\n{}\ngen-{ID}\n",
        "e".repeat(64),
        "f".repeat(64)
    );
    fs::create_dir_all(f.0.join("root/.breenix-flash")).unwrap();
    f.write("root/.breenix-flash/manifest", manifest.as_bytes(), 0o600);
    let receipt = "root/.breenix-flash/committed";
    f.write(receipt, format!("{}\n", "a".repeat(32)).as_bytes(), 0o600);
    // A trial whose kept service table names a program the image lacks
    // (etc_reconcile's refusal in /run) is not confirmed, so the host does not commit it.
    fs::create_dir_all(f.0.join("run/breenix")).unwrap();
    let refusal = "/etc/breenix/services [bsshd] /usr/sbin/bsshd\n";
    f.write("run/breenix/etc-refused", refusal.as_bytes(), 0o644);
    let error = installer::paired::verify_fixture(&f.0, &inventory).unwrap_err();
    assert!(error.contains(refusal.trim()), "{error}");
    fs::remove_file(f.0.join("run/breenix/etc-refused")).unwrap();
    installer::paired::verify_fixture(&f.0, &inventory).unwrap();
    // A verified trial can still roll back to the old root with this same /var.
    assert!(
        f.read(installed) == records.to_string().as_bytes(),
        "trial changed shared history"
    );
    f.write(receipt, format!("{token}\n").as_bytes(), 0o600);
    installer::paired::verify_fixture(&f.0, &inventory).unwrap();
    assert_eq!(f.read("usr/bin/clear"), b"image");
    assert_eq!(
        f.read(&format!(".breenix-carried/{OLD}/usr/bin/clear")),
        b"installed"
    );
    let text = fs::read_to_string(f.0.join(installed)).unwrap();
    let Json::Object(active) = Json::parse(&text).unwrap() else {
        panic!("btest expects an object");
    };
    assert!(!active.contains_key("clear"));
    for name in ["reset", "local"] {
        assert_eq!(active[name].to_string(), records[name].to_string());
    }
    let result: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(result[".retired"][0]["commit"], commit);
    assert_eq!(result[".retired"][0]["history"], records["clear"]);
}

#[test]
fn btest_carry_requires_latest_bytes_and_image_commit() {
    let f = Fixture::new();
    fs::create_dir_all(f.0.join("var/lib/btest")).unwrap();
    let commit = "a".repeat(40);
    let image = serde_json::json!({
        "commit": commit, "packages": {"clear": "/bin/clear", "yes": "/bin/yes", "reset": "/bin/reset"}
    });
    let mut records = serde_json::json!({});
    for name in ["clear", "yes", "reset"] {
        f.write(&format!("bin/{name}"), b"installed", 0o755);
        let mut latest = serde_json::json!({
            "name": name, "path": format!("/bin/{name}"), "commit": commit,
            "sha256": installer::paired::digest(b"installed")
        });
        let first = latest.clone();
        if name == "yes" {
            latest["commit"] = "b".repeat(40).into();
        }
        records[name] = serde_json::json!([first, latest]);
    }
    f.write("bin/reset", b"local edit", 0o755);
    f.write(
        "var/lib/btest/installed.json",
        records.to_string().as_bytes(),
        0o600,
    );
    let inventory = f.inventory(&[
        (
            "/usr/lib/breenix/userland.json",
            "reg",
            0o644,
            "-",
            image.to_string().as_bytes(),
        ),
        ("/bin/clear", "reg", 0o755, "-", b"image"),
        ("/bin/yes", "reg", 0o755, "-", b"image"),
        ("/bin/reset", "reg", 0o755, "-", b"image"),
    ]);
    let report = f.apply(ID, OLD, &inventory, &mut || Ok(())).unwrap();
    let report: serde_json::Value = serde_json::from_str(&report).unwrap();
    assert_eq!(
        report["carried"],
        serde_json::json!(["/bin/reset", "/bin/yes"])
    );
    let archive = f.0.join(format!(".breenix-carried/{OLD}/bin"));
    assert!(!archive.join("clear").exists());
    assert_eq!(fs::read(archive.join("reset")).unwrap(), b"local edit");
    assert_eq!(fs::read(archive.join("yes")).unwrap(), b"installed");
    assert_eq!(f.read("bin/clear"), b"image");
}

#[test]
fn applies_inventory_over_clone_and_resumes_at_each_file() {
    let payload: &[(&str, &str, u32, &str, &[u8])] = &[
        ("/bin/bu", "reg", 0o755, "/bin/bu", b"multi"),
        ("/bin/echo", "reg", 0o755, "/bin/bu", b"multi"),
        ("/bin/first", "reg", 0o644, "-", b"same"),
        ("/bin/second", "reg", 0o644, "-", b"same"),
        ("/lib/runtime", "reg", 0o644, "-", b"runtime"),
        ("/sbin/getty", "reg", 0o755, "/bin/bu", b"multi"),
        ("/bin/su", "reg", 0o4755, "-", b"new-su"),
        ("/usr/link", "symlink", 0o777, "-", b"missing/target"),
        ("/usr/restore", "reg", 0o644, "-", b"required"),
    ];
    for cut in 0..payload.len() {
        let f = Fixture::new();
        f.write("bin/dropped", b"retired", 0o644);
        f.write("usr/restore", b"old", 0o644);
        f.write("bin/su", b"old", 0o4755);
        let pre = installer::paired::record_fixture(&f.0).unwrap();
        f.write(".breenix-image", pre.as_ref(), 0o600);
        f.write("bin/su", b"pet", 0o4755);
        f.write("usr/pet", b"pet", 0o644);
        f.write("home/keep", b"home", 0o644);
        f.write("bin/bu", b"multi", 0o755);
        f.write("bin/echo", b"multi", 0o755);
        f.write("sbin/getty", b"multi", 0o755);
        fs::hard_link(f.0.join("bin/bu"), f.0.join("bin/pet-link")).unwrap();
        fs::remove_file(f.0.join("usr/restore")).unwrap();
        let inventory = f.inventory(payload);
        let have = installer::paired::have_fixture(&f.0, &inventory).unwrap();
        for member in ["/bin/bu", "/bin/echo", "/sbin/getty"] {
            assert!(!have.iter().any(|entry| entry == member));
        }
        let mut seen = 0;
        assert!(
            f.apply(ID, OLD, &inventory, &mut || {
                seen += 1;
                if seen == cut + 1 {
                    Err("cut".into())
                } else {
                    Ok(())
                }
            })
            .is_err()
        );
        let receipt =
            f.apply(ID, OLD, &inventory, &mut || Ok(())).unwrap();
        assert!(receipt.contains("/usr/restore"));
        assert_eq!(
            installer::paired::verify_fixture(&f.0, &inventory).unwrap(),
            installer::paired::digest(&inventory)
        );
        assert_eq!(f.read("bin/su"), b"new-su");
        assert_eq!(f.meta("bin/su").mode() & 0o7777, 0o4755);
        let carried = format!(".breenix-carried/{OLD}/bin/su");
        assert_eq!(f.read(&carried), b"pet");
        assert_eq!(f.meta(&carried).mode() & 0o6000, 0);
        assert_eq!(f.read("bin/pet-link"), b"multi");
        assert_eq!(f.meta("bin/pet-link").nlink(), 1);
        assert_eq!(f.meta("bin/bu").nlink(), 3);
        assert_eq!(f.meta("bin/bu").ino(), f.meta("sbin/getty").ino());
        assert_ne!(f.meta("bin/first").ino(), f.meta("bin/second").ino());
        assert_eq!(f.read("usr/pet"), b"pet");
        assert_eq!(f.read("home/keep"), b"home");
        assert!(!f.0.join("bin/dropped").exists());
        assert!(!f.0.join(".breenix-incoming").exists());
        assert_eq!(
            fs::read_link(f.0.join("usr/link")).unwrap(),
            Path::new("missing/target")
        );
    }
}

#[test]
fn refuses_symlinked_parents_and_selection_leaves() {
    let f = Fixture::new();
    f.write("home/keep", b"intact", 0o644);
    let inventory = f.inventory(&[("/usr/lib/keep", "reg", 0o644, "-", b"bad")]);
    fs::remove_dir_all(f.0.join("usr/lib")).unwrap();
    symlink(f.0.join("home"), f.0.join("usr/lib")).unwrap();
    assert!(f.apply(ID, OLD, &inventory, &mut || Ok(())).is_err());
    assert!(installer::paired::select_fixture(&f.0, "version").is_err());
    fs::remove_file(f.0.join("usr/lib")).unwrap();
    fs::create_dir_all(f.0.join("usr/lib/breenix")).unwrap();
    symlink(
        f.0.join("home/keep"),
        f.0.join("usr/lib/breenix/rust-current"),
    )
    .unwrap();
    assert!(installer::paired::select_fixture(&f.0, "version").is_err());
    assert_eq!(f.read("home/keep"), b"intact");
}

#[test]
fn missing_baseline_carries_a_pet_edit_and_unknown_header_refuses() {
    let f = Fixture::new();
    f.write("lib/runtime", b"pet", 0o644);
    let inventory = f.inventory(&[("/lib/runtime", "reg", 0o644, "-", b"fresh")]);
    f.write(".breenix-image", b"BREENIX-IMAGE-99\0", 0o600);
    assert!(f.apply(ID, OLD, &inventory, &mut || Ok(())).is_err());
    assert_eq!(f.read("lib/runtime"), b"pet");
    fs::remove_file(f.0.join(".breenix-image")).unwrap();
    f.apply(ID, OLD, &inventory, &mut || Ok(())).unwrap();
    assert_eq!(
        f.read(&format!(".breenix-carried/{OLD}/lib/runtime")),
        b"pet"
    );
}

#[test]
fn interrupted_toolchain_conversion_preserves_previous_selection() {
    let booted = Fixture::new();
    let previous = Fixture::new();
    let shared = Fixture::new();
    fs::create_dir_all(shared.0.join("breenix/rust")).unwrap();
    shared.write("breenix/rust/CURRENT", b"old-version\n", 0o644);
    let current = shared.0.join("breenix/rust/CURRENT");
    let select = "usr/lib/breenix/rust-current";
    let path = previous.0.as_path();
    let convert = |writable, checkpoint: &mut dyn FnMut() -> Result<(), String>| {
        installer::paired::convert_fixture(&booted.0, &shared.0, &[(path, writable)], checkpoint)
    };
    assert!(convert(false, &mut || Ok(()))
        .unwrap_err()
        .contains("PREVIOUS"));
    assert_eq!(fs::read(&current).unwrap(), b"old-version\n");
    assert!(!previous.0.join(select).exists());
    assert_eq!(
        convert(true, &mut || Err("power cut".into())).unwrap_err(),
        "power cut"
    );
    assert_eq!(previous.read(select), b"old-version\n");
    assert_eq!(fs::read(&current).unwrap(), b"old-version\n");
    assert!(!booted.0.join(select).exists());
    convert(true, &mut || Ok(())).unwrap();
    assert_eq!(booted.read(select), previous.read(select));
    assert_eq!(
        fs::read_link(&current).unwrap(),
        Path::new("/usr/lib/breenix/rust-current")
    );

    fs::remove_dir_all(shared.0.join("breenix/rust")).unwrap();
    fs::create_dir_all(shared.0.join("home")).unwrap();
    shared.write("home/CURRENT", b"outside", 0o644);
    symlink(shared.0.join("home"), shared.0.join("breenix/rust")).unwrap();
    assert!(convert(true, &mut || Ok(())).is_err());
    assert_eq!(shared.read("home/CURRENT"), b"outside");
}

#[test]
fn runtime_readback_rejects_mismatched_bytes() {
    let root = Fixture::new();
    let opt = Fixture::new();
    let version = opt.0.join("old-version");
    fs::create_dir_all(version.join("bin")).unwrap();
    opt.write("old-version/bin/rustc", b"rustc", 0o755);
    root.write("usr/lib/breenix/rust-current", b"old-version\n", 0o644);
    root.write("lib/libc.so", b"libc", 0o755);
    root.write("lib/ld-breenix.so", b"loader", 0o755);
    let facts = |bytes: &[u8]| {
        serde_json::json!({
            "size": bytes.len(), "mode": "0755", "sha256": installer::paired::digest(bytes)
        })
    };
    let manifest = serde_json::json!({
        "id": "old-version", "files": {"bin/rustc": facts(b"rustc")},
        "runtime": {"/lib/libc.so": facts(b"libc"), "/lib/ld-breenix.so": facts(b"loader")}
    });
    opt.write(
        "old-version/MANIFEST.json",
        manifest.to_string().as_bytes(),
        0o444,
    );
    installer::paired::verify_runtime_fixture(&root.0, &opt.0).unwrap();
    root.write("lib/libc.so", b"oops", 0o755);
    assert!(installer::paired::verify_runtime_fixture(&root.0, &opt.0)
        .unwrap_err()
        .contains("/lib/libc.so"));
}

/// The R240's paired deploy of dfe80725 stopped verify with "missing toolchain runtime
/// libc.so": the box's manifest, written by scripts/devbox/toolchain.py, keys its runtime
/// rows `/lib/libc.so` and `/lib/ld-breenix.so` (tests/devbox_toolchain_test.py pins that),
/// and the check looked for bare names, which toolchain.py does not write. A row must name
/// one file directly in `/lib`; the 8 rows below that do not are refused.
#[test]
fn runtime_readback_reads_the_producers_lib_paths() {
    let root = Fixture::new();
    let opt = Fixture::new();
    fs::create_dir_all(opt.0.join("old-version/bin")).unwrap();
    opt.write("old-version/bin/rustc", b"rustc", 0o755);
    root.write("usr/lib/breenix/rust-current", b"old-version\n", 0o644);
    root.write("lib/libc.so", b"libc", 0o755);
    root.write("lib/ld-breenix.so", b"loader", 0o755);
    fs::create_dir_all(root.0.join("etc")).unwrap();
    root.write("etc/libc.so", b"libc", 0o755);
    let facts = |bytes: &[u8]| {
        serde_json::json!({
            "size": bytes.len(), "mode": "0755", "sha256": installer::paired::digest(bytes)
        })
    };
    let check = |runtime: serde_json::Value| {
        let manifest = serde_json::json!({
            "id": "old-version", "files": {"bin/rustc": facts(b"rustc")}, "runtime": runtime
        });
        let path = opt.0.join("old-version/MANIFEST.json");
        let _ = fs::remove_file(&path);
        opt.write("old-version/MANIFEST.json", manifest.to_string().as_bytes(), 0o444);
        installer::paired::verify_runtime_fixture(&root.0, &opt.0)
    };
    check(serde_json::json!({
        "/lib/ld-breenix.so": facts(b"loader"), "/lib/libc.so": facts(b"libc")
    }))
    .unwrap();
    let error = check(serde_json::json!({
        "libc.so": facts(b"libc"), "ld-breenix.so": facts(b"loader")
    }))
    .unwrap_err();
    assert!(error.contains("/lib/libc.so"), "{error}");
    let error = check(serde_json::json!({"/lib/libc.so": facts(b"libc")})).unwrap_err();
    assert!(error.contains("/lib/ld-breenix.so"), "{error}");
    for unsafe_path in [
        "libc.so",
        "/etc/libc.so",
        "/lib/../etc/libc.so",
        "/lib//libc.so",
        "/lib/./libc.so",
        "/lib/sub/libc.so",
        "/lib/libc.so/",
        "/lib/",
    ] {
        let error = check(serde_json::json!({
            "/lib/libc.so": facts(b"libc"), "/lib/ld-breenix.so": facts(b"loader"),
            unsafe_path: facts(b"libc")
        }))
        .unwrap_err();
        assert!(error.contains("unsafe toolchain"), "{unsafe_path}: {error}");
    }
}

/// The rehearsal on the built image (paired_image.rs) first stopped verify with a bare
/// "No such file or directory": the toolchain check named neither the selection, the
/// version directory, its manifest nor `/lib`. On the box that is a stopped deploy whose
/// error names no path. Each missing piece must be named.
#[test]
fn runtime_readback_names_what_is_missing() {
    let root = Fixture::new();
    let opt = Fixture::new();
    let check = || installer::paired::verify_runtime_fixture(&root.0, &opt.0).unwrap_err();
    let error = check();
    assert!(error.contains("/usr/lib/breenix/rust-current"), "{error}");
    root.write("usr/lib/breenix/rust-current", b"old-version\n", 0o644);
    let error = check();
    assert!(error.contains("/opt/breenix/rust/old-version"), "{error}");
    fs::create_dir_all(opt.0.join("old-version/bin")).unwrap();
    let error = check();
    assert!(error.contains("/opt/breenix/rust/old-version/MANIFEST.json"), "{error}");
    opt.write("old-version/bin/rustc", b"rustc", 0o755);
    let facts = |bytes: &[u8]| {
        serde_json::json!({
            "size": bytes.len(), "mode": "0755", "sha256": installer::paired::digest(bytes)
        })
    };
    let manifest = serde_json::json!({
        "id": "old-version", "files": {"bin/rustc": facts(b"rustc")},
        "runtime": {"/lib/libc.so": facts(b"libc"), "/lib/ld-breenix.so": facts(b"loader")}
    });
    opt.write("old-version/MANIFEST.json", manifest.to_string().as_bytes(), 0o444);
    fs::remove_dir_all(root.0.join("lib")).unwrap();
    let error = check();
    assert!(error.contains("/lib"), "{error}");
}

/// DEV-55. The R240's running root carries #3208's diagnostic loader (ed076ff2) at
/// /lib/ld-breenix.so, while its selected toolchain's runtime entry, the repository pin and
/// the kept /lib/.ld-breenix.so-before-1a4e95a2 are 1a4e95a2. The image carries no /lib, so
/// the draft kept the clone's loader and verify refused it. The selected entry is the source
/// of truth: apply writes the draft's /lib runtime from bytes whose size and SHA-256 match
/// the entry (an uploaded object, or a file already in the draft's /lib), and moves the
/// loader the draft held into .breenix-carried/<previous>/, as design 4.3 does for a locally
/// changed managed file. With no such bytes, apply refuses before it moves anything.
#[test]
fn apply_writes_the_selected_runtime_into_the_draft() {
    const NEXT: &str = "20261128T000000Z-metal";
    let opt = Fixture::new();
    fs::create_dir_all(opt.0.join("pinned/bin")).unwrap();
    opt.write("pinned/bin/rustc", b"rustc", 0o755);
    let facts = |bytes: &[u8]| {
        serde_json::json!({
            "size": bytes.len(), "mode": "0755", "sha256": installer::paired::digest(bytes)
        })
    };
    let manifest = serde_json::json!({
        "id": "pinned", "files": {"bin/rustc": facts(b"rustc")},
        "runtime": {"/lib/libc.so": facts(b"libc"), "/lib/ld-breenix.so": facts(b"pinned loader")}
    });
    opt.write("pinned/MANIFEST.json", manifest.to_string().as_bytes(), 0o444);
    // The box: a baseline that predates the devbox runtime, then the runtime sync, then the
    // diagnostic loader delivered over it with the pinned one kept beside it.
    let draft = || {
        let f = Fixture::new();
        f.write("usr/lib/breenix/rust-current", b"pinned\n", 0o644);
        let pre = installer::paired::record_fixture(&f.0).unwrap();
        f.write(".breenix-image", pre.as_ref(), 0o600);
        f.write("lib/libc.so", b"libc", 0o755);
        f.write("lib/ld-breenix.so", b"diagnostic loader", 0o755);
        f
    };
    let rows: &[(&str, &str, u32, &str, &[u8])] = &[("/bin/tool", "reg", 0o755, "-", b"tool")];

    let f = draft();
    f.write("lib/.ld-breenix.so-before-pinned", b"pinned loader", 0o755);
    let inventory = f.inventory(rows);
    let receipt = installer::paired::apply_fixture(&f.0, &opt.0, ID, OLD, &inventory, &mut || {
        Ok(())
    })
    .unwrap();
    let receipt: serde_json::Value = serde_json::from_str(&receipt).unwrap();
    assert_eq!(receipt["carried"], serde_json::json!(["/lib/ld-breenix.so"]), "{receipt}");
    assert!(!receipt["onBox"].to_string().contains("/lib/libc.so"), "{receipt}");
    assert_eq!(f.read("lib/ld-breenix.so"), b"pinned loader");
    assert_eq!(f.meta("lib/ld-breenix.so").mode() & 0o7777, 0o755);
    assert_eq!(f.meta("lib/ld-breenix.so").nlink(), 1);
    assert_eq!(
        f.read(&format!(".breenix-carried/{OLD}/lib/ld-breenix.so")),
        b"diagnostic loader"
    );
    assert!(!f.0.join(format!(".breenix-carried/{OLD}/lib/libc.so")).exists());
    assert_eq!(f.read("lib/libc.so"), b"libc");
    assert_eq!(f.read("lib/.ld-breenix.so-before-pinned"), b"pinned loader");
    installer::paired::verify_runtime_fixture(&f.0, &opt.0).unwrap();
    assert_eq!(
        installer::paired::verify_fixture(&f.0, &inventory).unwrap(),
        installer::paired::digest(&inventory)
    );
    // The new baseline lists the runtime, so the next pair replaces a previous managed
    // runtime without carrying it, and keeps a matching one.
    let baseline = f.read(".breenix-image");
    for name in ["lib/libc.so\0", "lib/ld-breenix.so\0"] {
        assert!(
            baseline.windows(name.len()).any(|window| window == name.as_bytes()),
            "{name}"
        );
    }
    fs::create_dir_all(f.0.join(".breenix-incoming/objects")).unwrap();
    let inventory = f.inventory(rows);
    let receipt =
        installer::paired::apply_fixture(&f.0, &opt.0, NEXT, ID, &inventory, &mut || Ok(()))
            .unwrap();
    assert!(receipt.contains(r#""carried":[]"#), "{receipt}");
    assert!(!f.0.join(format!(".breenix-carried/{ID}")).exists());

    // An uploaded object named by the entry's SHA-256 is a source too.
    let f = draft();
    f.write(
        &format!(
            ".breenix-incoming/objects/{}",
            installer::paired::digest(b"pinned loader")
        ),
        b"pinned loader",
        0o600,
    );
    let inventory = f.inventory(rows);
    installer::paired::apply_fixture(&f.0, &opt.0, ID, OLD, &inventory, &mut || Ok(())).unwrap();
    assert_eq!(f.read("lib/ld-breenix.so"), b"pinned loader");
    installer::paired::verify_runtime_fixture(&f.0, &opt.0).unwrap();

    // Bytes that only share the size or the name are not a source: apply names the file and
    // the entry, and the draft's loader stays where it was.
    let f = draft();
    f.write("lib/.ld-breenix.so-before-other", b"pinned Loader", 0o755);
    let inventory = f.inventory(rows);
    let error =
        installer::paired::apply_fixture(&f.0, &opt.0, ID, OLD, &inventory, &mut || Ok(()))
            .unwrap_err();
    assert!(error.contains("/lib/ld-breenix.so"), "{error}");
    assert!(
        error.contains(&installer::paired::digest(b"pinned loader")),
        "{error}"
    );
    assert_eq!(f.read("lib/ld-breenix.so"), b"diagnostic loader");
    assert!(!f.0.join(".breenix-carried").exists());
}

#[test]
fn publication_keeps_epoch_outside_the_draft_and_refuses_changed_or_stale_boot() {
    let f = Fixture::new();
    f.write("home/keep", b"home", 0o644);
    let inventory = f.inventory(&[("/bin/tool", "reg", 0o755, "-", b"application")]);
    let state = Fixture::new();
    state.write("epoch", b"10\n1-2-3\ngen-old\n", 0o600);
    f.apply(ID, OLD, &inventory, &mut || Ok(())).unwrap();
    assert!(!f.0.join(".breenix-incoming").exists());
    let e1 = state.read("epoch");

    let mut steps = Vec::new();
    let mut publish = |boot, epoch, pending| {
        steps.clear();
        let result = installer::paired::publish_fixture(&e1, boot, "gen-old", epoch, |op| {
            steps.push(op.to_string());
            if op == "pending" && pending {
                Err("pending keys".into())
            } else {
                Ok(())
            }
        });
        (result, steps.clone())
    };
    assert_eq!(
        publish("1-2-3", 10, false),
        (
            Ok(()),
            vec!["detach".into(), "pending".into(), "rename".into()]
        )
    );
    let (result, steps) = publish("1-2-3", 11, false);
    assert!(result.unwrap_err().contains("epoch 10 -> 11"));
    assert_eq!(steps, ["detach", "thaw", "delete"]);
    let (result, steps) = publish("1-2-3", 10, true);
    assert_eq!(result.unwrap_err(), "pending keys");
    assert_eq!(steps, ["detach", "pending", "thaw"]);
    let (result, steps) = publish("4-5-6", 10, false);
    assert!(result.unwrap_err().contains("another boot"));
    assert!(steps.is_empty());
}

#[test]
fn reclaim_restarts_after_each_durable_delete_and_each_draft_publication_state() {
    let booted = format!("gen-{OLD}");
    let previous = "gen-20261127T224742Z-metal".to_string();
    let unpromoted = "gen-20261127T234000Z-metal".to_string();
    let draft = format!("{ID}.new");
    let published = format!("gen-{ID}");
    let retained = vec![previous.clone(), unpromoted.clone()];

    for snapshot in [None, Some(&draft), Some(&published)] {
        let mut initial = std::collections::BTreeMap::from([
            ("default".to_string(), 1),
            (booted.clone(), 2),
            (previous.clone(), 3),
            (unpromoted.clone(), 4),
            ("gen-keep-by-hand".to_string(), 5),
            ("gen-20261127T220000Z-metal".to_string(), 6),
        ]);
        if let Some(name) = snapshot {
            initial.insert(name.clone(), 7);
        }
        let expected = initial.len() - 5;
        for cut in 0..=expected {
            let mut roots = initial.clone();
            let candidates = installer::paired::reclaim_fixture(&roots, &retained, &booted);
            assert_eq!(candidates.len(), expected);
            for name in candidates.into_iter().take(cut) {
                roots.remove(&name).unwrap();
            }
            for name in installer::paired::reclaim_fixture(&roots, &retained, &booted) {
                roots.remove(&name).unwrap();
            }
            assert_eq!(roots.len(), 5);
            for kept in [
                "default",
                &booted,
                &previous,
                &unpromoted,
                "gen-keep-by-hand",
            ] {
                assert!(roots.contains_key(kept));
            }
        }
    }
}

/// The built image carries `rust-std-child_test` and a hard link to it whose final byte is
/// 0xff (scripts/install-layout.sh), for the rust-std suite's non-UTF-8 current_exe case.
/// Apply must record that path in the draft's baseline, and the next apply must read it back.
/// Linux only: APFS refuses a file name that is not UTF-8 (EILSEQ) before the installer sees it.
#[cfg(target_os = "linux")]
#[test]
fn applies_and_rereads_a_non_utf8_payload_path() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    const CHILD: &[u8] = b"/usr/libexec/breenix/rust-std-child_test";
    const LINK: &[u8] = b"/usr/libexec/breenix/rust-std-child_test\xff";
    const NEXT: &str = "20261128T000000Z-metal";
    let rows: &[(&[u8], &str, u32, &[u8], &[u8])] = &[
        (b"/usr/libexec", "dir", 0o755, b"-", b""),
        (b"/usr/libexec/breenix", "dir", 0o755, b"-", b""),
        (CHILD, "reg", 0o755, CHILD, b"child"),
        (LINK, "reg", 0o755, CHILD, b"child"),
    ];
    let f = Fixture::new();
    f.write("home/keep", b"home", 0o644);
    let inventory = f.inventory_bytes(rows);
    f.apply(ID, OLD, &inventory, &mut || Ok(())).unwrap();
    assert_eq!(
        installer::paired::verify_fixture(&f.0, &inventory).unwrap(),
        installer::paired::digest(&inventory)
    );
    let link = f.0.join(OsStr::from_bytes(&LINK[1..]));
    assert_eq!(fs::read(&link).unwrap(), b"child");
    assert_eq!(fs::metadata(&link).unwrap().ino(), f.meta("usr/libexec/breenix/rust-std-child_test").ino());
    let baseline = f.read(".breenix-image");
    let row = [&b"\t"[..], &LINK[1..], b"\0"].concat();
    assert!(baseline.windows(row.len()).any(|window| window == row));

    // A second generation over the first reads that baseline back.
    fs::create_dir_all(f.0.join(".breenix-incoming/objects")).unwrap();
    let inventory = f.inventory_bytes(rows);
    f.apply(NEXT, ID, &inventory, &mut || Ok(())).unwrap();
    assert!(!f.0.join(format!(".breenix-carried/{ID}")).exists());
    assert_eq!(fs::read(&link).unwrap(), b"child");
    assert_eq!(f.read("home/keep"), b"home");
}
