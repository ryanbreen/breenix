//! Standalone host regression for the metal installer. Compile this entry point
//! directly with rustc.
#[cfg(not(test))]
#[allow(dead_code)]
#[path = "../userspace/programs/src/persistent_install.rs"]
mod installer;

#[cfg(not(test))]
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

#[cfg(not(test))]
fn image(root: &Path, name: &str) {
    fs::create_dir(root).unwrap();
    for dir in ["bin", "etc", "root"] {
        fs::create_dir(root.join(dir)).unwrap();
    }
    fs::write(root.join("bin/payload"), name).unwrap();
}

#[cfg(not(test))]
fn main() {
    let scratch = std::env::args_os().nth(1).expect("an empty fixture directory");
    let scratch = Path::new(&scratch);
    if std::env::args().nth(2).as_deref() == Some("legacy-breenfs") {
        return legacy_breenfs(scratch);
    }
    if std::env::args().nth(2).as_deref() == Some("flat-socket") {
        return flat_socket(scratch);
    }
    let old = scratch.join("old-image");
    let new = scratch.join("new-image");
    let system = scratch.join("system");
    image(&old, "old image");
    image(&new, "new image");
    fs::create_dir(&system).unwrap();
    fs::write(old.join("bin/retired"), b"old image only").unwrap();
    let result = installer::install_tree_from(&old, &system, "old", None, &mut || Ok(()));
    assert!(result.is_ok(), "{:?}", result.err());
    let live = system.join(".breenix-generations/old");
    fs::write(live.join("bin/payload"), b"delivered on the box").unwrap();
    fs::set_permissions(live.join("bin/payload"), fs::Permissions::from_mode(0o4755)).unwrap();
    fs::write(live.join("bin/local"), b"created on the box").unwrap();
    fs::write(live.join("bin/adopted"), b"identical to new image").unwrap();
    fs::write(new.join("bin/adopted"), b"identical to new image").unwrap();

    let error = installer::install_tree_from(&new, &system, "new", Some("old"), &mut || {
        panic!("the guard must run before the installer changes the system")
    }).err().expect("upgrading with local files must refuse");
    assert!(error.contains("/bin/local"), "{error}");
    assert!(error.contains("/bin/payload"), "{error}");
    assert!(!error.contains("/bin/retired"), "{error}");
    assert!(!error.contains("/bin/adopted"), "{error}");
    assert!(!system.join(".breenix-generations/new.new").exists());

    let result = installer::install_tree_with_local(&new, &system, "new", Some("old"), true, None, &mut || Ok(()));
    assert!(result.is_ok(), "{:?}", result.err());
    let next = system.join(".breenix-generations/new");
    assert_eq!(fs::read(next.join("bin/payload")).unwrap(), b"new image");
    assert_eq!(fs::read(next.join("bin/local")).unwrap(), b"created on the box");
    let archived = next.join(".breenix-carried/old/bin/payload");
    assert_eq!(fs::read(&archived).unwrap(), b"delivered on the box");
    assert_eq!(fs::metadata(archived).unwrap().permissions().mode() & 0o7777, 0o755);
    assert!(!next.join("bin/retired").exists());
    assert_eq!(fs::read(live.join("bin/payload")).unwrap(), b"delivered on the box");
}

#[cfg(not(test))]
fn legacy_breenfs(scratch: &Path) {
    use installer::local::LocalFiles;

    let current = scratch.join("current");
    let source = scratch.join("incoming");
    image(&current, "old image");
    image(&source, "new image");
    fs::write(current.join("bin/retired"), b"old image only").unwrap();
    fs::write(current.join(".complete"), b"BREENIX-USERLAND 2\nold\n").unwrap();

    let result = LocalFiles::inspect(&current, &source, true, false, || Ok(true));
    let files = result.unwrap_or_else(|error| panic!("the legacy BreenFS image should upgrade: {error}"));
    assert!(files.is_empty(), "the legacy image should use the empty draft");

    let migrated = LocalFiles::inspect(&current, &source, true, false, || Ok(false));
    assert!(migrated.err().unwrap().contains("/bin/payload"));

    let ext2 = LocalFiles::inspect(&current, &source, false, false, || panic!("ext2 has no BreenFS snapshots"));
    assert!(ext2.err().unwrap().contains("/bin/payload"));

    fs::write(current.join(".breenix-image"), b"BREENIX-IMAGE-1\0").unwrap();
    let with_baseline = LocalFiles::inspect(&current, &source, true, false, || panic!("the manifest takes precedence"));
    assert!(with_baseline.err().unwrap().contains("/bin/payload"));
}

/// A booted flat ext2 root keeps init's control socket under /run. Its server binds it
/// again each boot, so it is not on-box userland, and it does not stop a carried install.
#[cfg(not(test))]
fn flat_socket(scratch: &Path) {
    use installer::local::LocalFiles;

    let current = scratch.join("flat");
    let source = scratch.join("incoming");
    image(&current, "flat image");
    image(&source, "new image");
    fs::create_dir_all(current.join("run/breenix")).unwrap();
    fs::write(current.join("etc/hosts"), b"on the box").unwrap();
    let _socket = std::os::unix::net::UnixListener::bind(current.join("run/breenix/svc.sock")).unwrap();

    let refused = LocalFiles::inspect(&current, &source, false, false, || Ok(false)).err().unwrap();
    assert!(refused.contains("rerun with --carry-local"), "{refused}");
    assert!(refused.contains("\"/etc/hosts\"") && !refused.contains("svc.sock"), "{refused}");
    let carried = LocalFiles::inspect(&current, &source, false, true, || Ok(false));
    assert!(carried.is_ok(), "{:?}", carried.err());
}

#[cfg(test)]
#[path = "fixtures/run_standalone.rs"]
mod standalone;

#[test]
fn installer_fixture() {
    standalone::run("tests/metal_userland_flash.rs", &[&[], &["legacy-breenfs"], &["flat-socket"]], false);
}
