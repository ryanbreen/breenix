//! Reading the password files as distributions install them: shadow(5) and
//! gshadow(5) may be group-readable (0640, group shadow); passwd and group
//! keep their exact mode.
use bu_accounts::{journal, Database};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

struct Root(PathBuf);
impl Root {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("bu-accounts-{name}-{}", std::process::id()));
        fs::create_dir_all(path.join("etc")).unwrap();
        let root = Self(path);
        root.write("passwd", "root:x:0:0:root:/root:/bin/sh\n", 0o644);
        root.write("group", "root:x:0:\n", 0o644);
        root.write("shadow", "root:*:20000:0:99999:7:::\n", 0o600);
        root.write("gshadow", "root:*::\n", 0o600);
        root
    }
    fn write(&self, name: &str, text: &str, mode: u32) {
        let path = self.0.join("etc").join(name);
        fs::write(&path, text).unwrap();
        self.mode(name, mode);
    }
    fn mode(&self, name: &str, mode: u32) {
        let path = self.0.join("etc").join(name);
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn shadow_may_be_group_readable() {
    let root = Root::new("shadow");
    for mode in [0o600, 0o640, 0o400] {
        root.mode("shadow", mode);
        assert!(Database::read_for_login(root.path()).is_ok(), "{mode:o}");
        assert!(Database::read(root.path()).is_ok(), "{mode:o}");
    }
    // Group write, other access, or execute stays refused.
    for mode in [0o660, 0o644, 0o604, 0o700, 0o4600] {
        root.mode("shadow", mode);
        assert!(Database::read_for_login(root.path()).is_err(), "{mode:o}");
    }
}

#[test]
fn only_the_password_files_relax() {
    let root = Root::new("public");
    root.mode("passwd", 0o640);
    assert!(Database::read_for_login(root.path()).is_err());
    root.mode("passwd", 0o644);
    root.mode("group", 0o640);
    assert!(Database::read(root.path()).is_err());
}

#[test]
fn gshadow_reads_the_same_way() {
    let root = Root::new("gshadow");
    root.mode("gshadow", 0o640);
    assert!(journal::read(root.path(), "gshadow", 0o600).unwrap().is_some());
    root.mode("gshadow", 0o660);
    assert!(journal::read(root.path(), "gshadow", 0o600).is_err());
    // The exact mode is still what a caller asking for another one gets.
    root.mode("gshadow", 0o640);
    assert!(journal::read(root.path(), "passwd", 0o600).is_err());
}
