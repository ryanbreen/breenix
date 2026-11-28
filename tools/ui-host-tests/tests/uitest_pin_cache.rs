//! Drive cached fixture identity checks with a clock and hash observation.
#[path = "../../../libs/libuitest/src/fixtures.rs"]
pub mod fixtures;

use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::Path,
    sync::atomic::{AtomicI64, AtomicUsize, Ordering::Relaxed},
};

static HASHES: AtomicUsize = AtomicUsize::new(0);
static NOW: AtomicI64 = AtomicI64::new(0);

fn checked(path: &Path, pin: &str) -> Result<(), String> {
    fixtures::checked_with(
        path,
        pin,
        || NOW.load(Relaxed),
        |bytes| {
            HASHES.fetch_add(1, Relaxed);
            fixtures::digest(bytes)
        },
    )
}

fn timestamps(path: &Path) -> i64 {
    let meta = fs::metadata(path).unwrap();
    meta.mtime().max(meta.ctime())
}

unsafe extern "C" {
    fn fork() -> i32;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
    fn _exit(code: i32) -> !;
    fn alarm(seconds: u32) -> u32;
}

#[test]
fn unchanged_identity_reuses_verification_including_after_fork() {
    let root = std::env::temp_dir().join(format!("pin-cache-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let path = root.join("input");
    fs::write(&path, b"pinned").unwrap();
    let pin = fixtures::digest(b"pinned");
    NOW.store(timestamps(&path) + 2, Relaxed);

    checked(&path, &pin).unwrap();
    checked(&path, &pin).unwrap();
    assert_eq!(HASHES.load(Relaxed), 1, "unchanged bytes were re-hashed");

    let child = unsafe { fork() };
    assert!(child >= 0);
    if child == 0 {
        unsafe { alarm(3) };
        let good = checked(&path, &pin).is_ok() && HASHES.load(Relaxed) == 1;
        unsafe { _exit(i32::from(!good)) };
    }
    let mut status = -1;
    assert_eq!(unsafe { waitpid(child, &mut status, 0) }, child);
    assert_eq!(status, 0, "forked supervisor lost verified input identity");

    fs::write(&path, b"mutate").unwrap();
    assert!(
        checked(&path, &pin).is_err(),
        "changed same-size input was accepted"
    );
    assert_eq!(HASHES.load(Relaxed), 2);
    fs::write(&path, b"pinned").unwrap();
    checked(&path, &pin).unwrap();
    let before = HASHES.load(Relaxed);
    let replacement = root.join("new");
    fs::write(&replacement, b"pinned").unwrap();
    fs::rename(&replacement, &path).unwrap();
    checked(&path, &pin).unwrap();
    assert_eq!(
        HASHES.load(Relaxed),
        before + 1,
        "replacement reused an old verification"
    );
    assert!(checked(&path, &"0".repeat(64)).is_err());

    let coarse = root.join("coarse");
    fs::write(&coarse, b"pinned").unwrap();
    let epoch = timestamps(&coarse);
    NOW.store(epoch, Relaxed);
    let before = HASHES.load(Relaxed);
    checked(&coarse, &pin).unwrap();
    checked(&coarse, &pin).unwrap();
    assert_eq!(
        HASHES.load(Relaxed),
        before + 2,
        "current timestamp epoch was cached"
    );
    fs::write(&coarse, b"mutate").unwrap();
    assert!(checked(&coarse, &pin).is_err());
    fs::write(&coarse, b"pinned").unwrap();
    NOW.store(timestamps(&coarse) + 1, Relaxed);
    let before = HASHES.load(Relaxed);
    checked(&coarse, &pin).unwrap();
    checked(&coarse, &pin).unwrap();
    assert_eq!(
        HASHES.load(Relaxed),
        before + 1,
        "closed epoch must be cached"
    );

    fs::remove_dir_all(root).unwrap();
}
