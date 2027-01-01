//! Mounts by descriptor (fsopen(2), fspick(2), fsconfig(2), fsmount(2), open_tree(2), move_mount(2),
//! and mount_setattr(2)) and the spreading of mounts (mount_namespaces(7), "SHARED SUBTREES"), for
//! the users suite. Linux gives each of these answers. Numbers and constants are the rust-lang libc
//! crate's.
use super::suite_mount::{mount, umount};
use super::{as_account, close, cpath, mkdir, ok, refused, rmdir, sc, want, Checked, Dir, O_RDWR};
use breenix_suite::suite::CaseResult;

const EBUSY: i64 = 16;
const ENODEV: i64 = 19;
const EINVAL: i64 = 22;
const EROFS: i64 = 30;
const NEWNS: u64 = 0x2_0000;
const MS_BIND: u64 = 0x1000;
const MS_REC: u64 = 0x4000;
const MS_PRIVATE: u64 = 1 << 18;
const MS_SLAVE: u64 = 1 << 19;
const MS_SHARED: u64 = 1 << 20;
const AT_FDCWD: i64 = -100;

const AT_RECURSIVE: u64 = 0x8000;
const OPEN_TREE_CLONE: u64 = 1;
const MOVE_MOUNT_F_EMPTY_PATH: u64 = 4;
const SET_FLAG: u64 = 0;
const SET_STRING: u64 = 1;
const CMD_CREATE: u64 = 6;
const CMD_RECONFIGURE: u64 = 7;
const RDONLY: u64 = 1;
const NOSUID: u64 = 2;
const NOATIME: u64 = 0x10;
const ATIME: u64 = 0x70;

fn fsopen(kind: &str) -> i64 { sc(430, &[cpath(kind).as_ptr() as u64, 1]) }
fn fspick(path: &str) -> i64 { sc(433, &[AT_FDCWD as u64, cpath(path).as_ptr() as u64, 1]) }
fn fsmount(context: i64, attributes: u64) -> i64 { sc(432, &[context as u64, 1, attributes]) }

fn fsconfig(context: i64, command: u64, key: &str, value: &str) -> i64 {
    let (name, text) = (cpath(key), cpath(value));
    let at = |text: &[u8], given: bool| if given { text.as_ptr() as u64 } else { 0 };
    let key = at(name.to_bytes_with_nul(), !key.is_empty());
    let value = at(text.to_bytes_with_nul(), !value.is_empty());
    sc(431, &[context as u64, command, key, value, 0])
}

fn open_tree(path: &str, flags: u64) -> i64 {
    sc(428, &[AT_FDCWD as u64, cpath(path).as_ptr() as u64, flags])
}

fn place(tree: i64, path: &str) -> i64 {
    let (empty, path) = (cpath(""), cpath(path));
    let args = [tree as u64, empty.as_ptr() as u64, AT_FDCWD as u64, path.as_ptr() as u64, MOVE_MOUNT_F_EMPTY_PATH];
    sc(429, &args)
}

fn set_attributes(path: &str, flags: u64, set: u64, clear: u64, propagation: u64) -> i64 {
    let words = [set, clear, propagation, 0];
    let path = cpath(path);
    sc(442, &[AT_FDCWD as u64, path.as_ptr() as u64, flags, words.as_ptr() as u64, 32])
}

/// The options of the mount at `path` alone, by the last line that has it, or none.
fn options(path: &str) -> Result<Option<String>, String> {
    let list = std::fs::read_to_string("/proc/self/mountinfo").map_err(|e| format!("mountinfo: {e}"))?;
    let lines = list.lines().map(|line| line.split(' ').collect::<Vec<_>>());
    Ok(lines.filter(|line| line[4] == path).last().map(|line| line[5].replace(",relatime", "")))
}

fn has(path: &str, wanted: &str) -> Checked {
    let options = options(path)?;
    want(options.as_deref() == Some(wanted), format!("{path} has {options:?}, and not {wanted}"))
}

/// Run `case` in a folder of its own, in a mount namespace where no mount is shared.
fn apart(name: &str, folders: &[&str], case: impl FnOnce(&dyn Fn(&str) -> String) -> Checked) -> CaseResult {
    let dir = Dir::new(name, 0o755, 0, 0)?;
    let top = dir.path("top");
    ok("mkdir", mkdir(&top, 0o755))?;
    as_account(None, || {
        ok("unshare", sc(UNSHARE, &[NEWNS]))?;
        ok("making the mounts private", mount("none", "/", "", MS_REC | MS_PRIVATE, ""))?;
        ok("mounting the folder", mount("top", &top, "tmpfs", 0, ""))?;
        let path = |name: &str| format!("{top}/{name}");
        for folder in folders {
            ok("mkdir", mkdir(&path(folder), 0o755))?;
        }
        case(&path)
    })?;
    // The namespace has ended, and the folder is no mount point any more.
    for _ in 0..500 {
        if rmdir(&top) == 0 {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    Ok(ok("rmdir after the namespace's end", rmdir(&top)).map(|_| ())?)
}

#[cfg(target_arch = "x86_64")]
const UNSHARE: u64 = 272;
#[cfg(target_arch = "aarch64")]
const UNSHARE: u64 = 97;

pub(super) fn by_descriptor() -> CaseResult {
    apart("mount-calls", &["a", "b", "c"], |path| {
        let [a, b, c] = ["a", "b", "c"].map(path);
        refused("fsopen of no type", fsopen("nosuchfs"), ENODEV)?;
        let context = ok("fsopen", fsopen("tmpfs"))?;
        ok("an option", fsconfig(context, SET_STRING, "size", "64k"))?;
        refused("an unknown option", fsconfig(context, SET_FLAG, "bogus", ""), EINVAL)?;
        refused("fsmount before there is a filesystem", fsmount(context, 0), EINVAL)?;
        ok("the filesystem", fsconfig(context, CMD_CREATE, "", ""))?;
        refused("an option after that", fsconfig(context, SET_FLAG, "ro", ""), EBUSY)?;
        let tree = ok("fsmount", fsmount(context, NOSUID | NOATIME))?;
        refused("fsmount again", fsmount(context, 0), EBUSY)?;
        close(context);
        want(options(&a)?.is_none(), "it is mounted before move_mount")?;
        ok("move_mount", place(tree, &a))?;
        close(tree);
        has(&a, "rw,nosuid,noatime")?;

        // A copy with what is below it, and its attributes before it has a place.
        ok("mkdir", mkdir(&format!("{a}/in"), 0o755))?;
        ok("a mount below", mount("in", &format!("{a}/in"), "tmpfs", 0, ""))?;
        let tree = ok("open_tree", open_tree(&a, OPEN_TREE_CLONE | AT_RECURSIVE))?;
        ok("the place of the copy", place(tree, &b))?;
        close(tree);
        ok("read-only, all of it", set_attributes(&b, AT_RECURSIVE, RDONLY, 0, 0))?;
        has(&b, "ro,nosuid,noatime")?;
        has(&format!("{b}/in"), "ro")?;
        has(&format!("{a}/in"), "rw")?;
        refused("a file there", super::open(&format!("{b}/in/file"), O_RDWR | 0o100, 0o644), EROFS)?;
        refused("another access time alone", set_attributes(&b, 0, 0, NOATIME, 0), EINVAL)?;
        ok("another access time", set_attributes(&b, 0, 0, ATIME, 0))?;
        has(&b, "ro,nosuid")?;
        refused("attributes of no mount", set_attributes(&c, 0, RDONLY, 0, 0), EINVAL)?;

        // All or nothing, while a file is open for writing on one of them.
        let file = ok("open", super::open(&format!("{a}/in/file"), O_RDWR | 0o100, 0o644))?;
        refused("read-only meanwhile", set_attributes(&a, AT_RECURSIVE, RDONLY, 0, 0), EBUSY)?;
        has(&a, "rw,nosuid,noatime")?;
        close(file);

        // The options of a filesystem that is mounted, which no mount's own flags are.
        let context = ok("fspick", fspick(&a))?;
        ok("read-only", fsconfig(context, SET_FLAG, "ro", ""))?;
        ok("a file before that", super::open(&format!("{a}/file"), O_RDWR | 0o100, 0o644)).map(close)?;
        ok("the change", fsconfig(context, CMD_RECONFIGURE, "", ""))?;
        close(context);
        refused("a file after it", super::open(&format!("{a}/file"), O_RDWR, 0), EROFS)?;
        has(&a, "rw,nosuid,noatime")
    })
}

pub(super) fn spreading() -> CaseResult {
    apart("mount-spread", &["a", "a/x", "b", "c", "d"], |path| {
        let [a, b, c, d] = ["a", "b", "c", "d"].map(path);
        let there = |path: &str, wanted: bool| {
            want(options(path)?.is_some() == wanted, format!("{path} is a mount: {}", !wanted))
        };
        let on = |path: &str| ok("mount", mount("one", path, "tmpfs", 0, ""));
        ok("a mount", mount(&a, &a, "", MS_BIND, ""))?;
        ok("made shared", mount("none", &a, "", MS_SHARED, ""))?;
        for copy in [&b, &c, &d] {
            ok("a bind", mount(&a, copy, "", MS_BIND, ""))?;
        }
        ok("a slave", mount("none", &c, "", MS_SLAVE, ""))?;
        ok("a private one", mount("none", &d, "", MS_PRIVATE, ""))?;
        let [ax, bx, cx, dx] = [&a, &b, &c, &d].map(|top| format!("{top}/x"));

        // To its peers and to their slaves.
        on(&ax)?;
        for (at, wanted) in [(&bx, true), (&cx, true), (&dx, false)] {
            there(at, wanted)?;
        }
        // An unmount too, from a peer, and from a slave nowhere else.
        ok("unmounting at the slave", umount(&cx, 0))?;
        there(&ax, true)?;
        ok("unmounting at the peer", umount(&bx, 0))?;
        there(&ax, false)?;
        on(&cx)?;
        there(&ax, false)?;
        ok("unmounting", umount(&cx, 0))?;

        // The copies of a new namespace are peers as well.
        as_account(None, || {
            ok("unshare", sc(UNSHARE, &[NEWNS]))?;
            on(&bx).map(|_| ())
        })
        .map_err(|e| format!("in another namespace: {e:?}"))?;
        there(&ax, true)?;
        ok("unmounting", umount(&ax, 0))?;
        // And a private one of them gets nothing.
        as_account(None, || {
            ok("unshare", sc(UNSHARE, &[NEWNS]))?;
            ok("private", mount("none", "/", "", MS_REC | MS_PRIVATE, ""))?;
            on(&bx).map(|_| ())
        })
        .map_err(|e| format!("in another namespace: {e:?}"))?;
        there(&ax, false)?;
        refused("moving a mount that is on a shared one", {
            on(&ax)?;
            mount(&ax, &d, "", 0x2000, "")
        }, EINVAL)
    })
}
