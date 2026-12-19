use libbreenix::accounts::{replace, Lock};
use std::{fs, os::unix::fs::PermissionsExt};

#[test]
fn failed_publication_keeps_old_or_complete_new_and_removes_secret() {
    let root = std::env::temp_dir().join(format!("account-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let etc = root.join("etc");
    fs::create_dir(&etc).unwrap();
    fs::set_permissions(&etc, fs::Permissions::from_mode(0o755)).unwrap();
    let guard = Lock::acquire(&root).unwrap();
    for name in ["shadow", "gshadow"] {
        let path = etc.join(name);
        for stop in 1..=13 {
            fs::write(&path, b"old").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            let mut at = 0;
            let r = replace(&root, name, b"complete", 0o600, &mut || {
                at += 1;
                if at == stop {
                    Err("injected".into())
                } else {
                    Ok(())
                }
            });
            let bytes = fs::read(&path).unwrap();
            assert!(bytes == b"old" || bytes == b"complete");
            assert!(
                !etc.join(format!("{name}+")).exists(),
                "{name}, boundary {stop}"
            );
            if r.is_ok() {
                assert_eq!(bytes, b"complete");
                break;
            }
            assert_eq!(at, stop);
        }
    }
    drop(guard);
    fs::remove_dir_all(root).unwrap();
}
