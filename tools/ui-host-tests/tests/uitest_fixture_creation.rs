//! Exercise filesystem creation through the production fixture module.
#[path = "../../../libs/libuitest/src/fixtures.rs"]
pub mod fixtures;

use std::{cell::RefCell, fs, os::unix::fs::PermissionsExt, path::Path};

unsafe extern "C" {
    fn umask(mask: u32) -> u32;
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

fn inspect(root: &Path) {
    for entry in fs::read_dir(root).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if entry.file_type().unwrap().is_dir() {
            assert_eq!(mode(&path), 0o755, "{}", path.display());
            inspect(&path);
        } else if entry.file_name() == "ui-clock" {
            // The BGPT0001 extension is writable by session participants.
            assert_eq!(mode(&path), 0o666);
        } else {
            assert_eq!(mode(&path), 0o644, "{}", path.display());
        }
    }
}

#[test]
fn exact_modes_mask_restoration_and_no_file_rechmod() {
    let base = std::env::temp_dir().join(format!("ui-create-{}", std::process::id()));
    fs::create_dir(&base).unwrap();
    let previous = unsafe { umask(0o077) };
    for mask in [0o077, 0o000, 0o027] {
        unsafe { umask(mask) };
        let chmods = RefCell::new(Vec::new());
        let root = base.join("session");
        fixtures::prepare_with(&root, |path, mode| {
            chmods
                .borrow_mut()
                .push(path.strip_prefix(&root).unwrap().to_owned());
            fs::set_permissions(path, fs::Permissions::from_mode(mode))
        })
        .unwrap();

        assert_eq!(
            unsafe { umask(mask) },
            mask,
            "fixture leaked its creation mask"
        );
        assert_eq!(mode(&root), 0o755);
        inspect(&root);
        assert_eq!(
            fs::read(root.join("etc/fonts.conf")).unwrap(),
            fixtures::FONT_CONFIG
        );
        let clock = fs::read(root.join("ui-clock")).unwrap();
        assert_eq!(clock.len(), libbreenix::ui_clock::PAGE_BYTES);
        assert_eq!(&clock[..8], b"BGCLK001");
        assert_eq!(&clock[72..80], b"BGPT0001");
        assert_eq!(&clock[24..32], &fixtures::WALL_BASE_NS.to_le_bytes());
        assert_eq!(
            chmods.into_inner(),
            ["", "etc", "home", "var", "var/log", "fixtures"].map(std::path::PathBuf::from),
            "ordinary fixture files must be created at their final mode"
        );
        fs::remove_dir_all(root).unwrap();
    }
    fs::write(base.join("file"), b"x").unwrap();
    assert!(fixtures::prepare(&base.join("file/child")).is_err());
    assert_eq!(unsafe { umask(previous) }, 0o027);
    fs::remove_dir_all(base).unwrap();
}
