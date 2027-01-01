//! Directories whose pathnames no call could take or give, and what leads to them.
use super::*;
use crate::vfs::{names::PATH_MAX, RenameMode};

pub fn breenfs() -> Tree {
    Tree::on("breenfs", |root| held_rmdir::mount(&held_rmdir::journalled(), root))
}

/// The directory `ino` of `tree`, to be entered.
fn dir(tree: &Tree, ino: u64) -> WorkingDir {
    WorkingDir::Fs { mount: Mount(tree.root), dir: tree.fs.open(ino).unwrap() }
}

/// `levels` directories named `name`, each in the one before it, from the root's down.
fn chain(tree: &Tree, name: &[u8], levels: usize) -> Vec<u64> {
    let mut above = tree.fs.root().unwrap();
    (0..levels)
        .map(|_| {
            above = directory(tree.fs.as_ref(), above, name);
            above
        })
        .collect()
}

fn ino(found: Result<native_namei::Resolved<Vec<u8>>, u64>) -> Result<u64, u64> {
    match found?.target {
        Target::Inode { ino, .. } => Ok(ino),
        Target::Absent { .. } => Err(ENOENT as u64),
        _ => panic!("on no filesystem"),
    }
}

// path_resolution(7): PATH_MAX limits the text that a call is given, and not where that leads
// from. What a call costs there does not depend on how deep it is.
#[test]
fn a_directory_of_any_depth_is_worked_in() {
    for make in [Tree::new, breenfs as fn() -> Tree] {
        let tree = make();
        let dirs = chain(&tree, b"d", 6000);
        let caller = Caller::new();
        let cost = |level: usize| {
            let _ = caller.enter(dir(&tree, dirs[level]));
            let paths = [&b"d/d"[..], b"../d", b"../../d/d/d", b"none"];
            let found = paths.map(|path| ino(caller.walk(path)));
            assert_eq!(found, [Ok(dirs[level + 2]), Ok(dirs[level]), Ok(dirs[level + 1]), Err(ENOENT as u64)]);
            registry::acquisition_test::count(|| paths.map(|path| drop(caller.walk(path)))).1
        };
        assert_eq!(cost(5990), cost(5));
        // getcwd(2), and the link of proc_pid_cwd(5), at the last pathname that fits and the next.
        assert_eq!(caller.enter(dir(&tree, dirs[2046])).map(|path| path.len()), Ok(PATH_MAX - 2));
        assert_eq!(caller.enter(dir(&tree, dirs[2047])), Err(ENAMETOOLONG as u64));
        assert_eq!(native_namei::shown_dir(&dir(&tree, dirs[2047])), Err(ENAMETOOLONG as u64));
        // A walk keeps the last of its directories only, and finds the others again.
        let down = [&b"d/"[..]; 1700].concat();
        for up in [1, 31, 32, 33, 63, 64, 65, 200] {
            let path = [&down[..], &b"../".repeat(up)].concat();
            assert_eq!(ino(caller.walk(&path)), Ok(dirs[3747 - up]), "{up}");
        }
        assert_eq!(ino(caller.walk(&b"../".repeat(1300))), Ok(dirs[747]));
    }
}

// path_resolution(7) and symlink(7): what is left of a pathname and of the links in it may come
// to more than PATH_MAX.
#[test]
fn links_lead_further_than_one_pathname() {
    let tree = Tree::new();
    let dirs = chain(&tree, b"d", 5000);
    let root = tree.fs.root().unwrap();
    let link = |above: u64, name: &[u8], target: &[u8]| {
        tree.fs.create(above, name, NewNode::Symlink { attrs: InodeAttrs::new(0o777, 0, 0), target }).unwrap();
    };
    let long = [&b"d/"[..]; 1500].concat();
    link(root, b"one", &long);
    link(dirs[1499], b"two", &[&long[..], b"two"].concat());
    link(dirs[2999], b"two", &[&b"///"[..], &long].concat());
    let caller = Caller::new();
    assert_eq!(ino(caller.walk(&[&b"/one/two/"[..], &long].concat())), Ok(dirs[2999]));
    assert_eq!(ino(caller.walk(b"/one/two//")), Ok(dirs[1499]), "the last one is absolute");
    link(root, b"round", b"round/d");
    assert_eq!(ino(caller.walk(b"/round")), Err(ELOOP as u64));
}

// The order of errors, as a black-box run on Linux shows it.
#[test]
fn a_name_has_its_limit_where_it_is_looked_up() {
    let tree = Tree::new();
    let root = tree.fs.root().unwrap();
    tree.fs.create(root, b"file", NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap();
    let caller = Caller::new();
    let long = [b'n'; 256];
    for (before, errno) in [(&b"/"[..], ENAMETOOLONG), (b"/a/", ENAMETOOLONG), (b"/none/", ENOENT), (b"/file/", ENOTDIR)] {
        assert_eq!(ino(caller.walk(&[before, &long].concat())), Err(errno as u64), "{before:?}");
    }
    assert_eq!(ino(caller.walk(&long[1..])), Err(ENOENT as u64));
}

// mount(2): a process can be in a directory that another one takes out of what a bind mount
// shows. `..` leads on from there to nothing that the mount does not show.
#[test]
fn a_rename_out_of_a_bind_mount_leads_nowhere() {
    for make in [Tree::new, breenfs as fn() -> Tree] {
        let tree = make();
        let fs = tree.fs.as_ref();
        let root = fs.root().unwrap();
        let sub = directory(fs, fs.lookup(root, b"a").unwrap(), b"sub");
        let (out, stays) = (directory(fs, sub, b"out"), directory(fs, sub, b"stays"));
        let low = directory(fs, out, b"low");
        mount_ops::bind(tree.root, fs.open(sub).unwrap(), tree.at_root(b"b"), false).unwrap();
        let caller = Caller::new();
        assert_eq!(caller.chdir(b"/b/out/low").unwrap(), b"/b/out/low");
        assert_eq!(ino(caller.walk(b"../..")), Ok(sub));
        let rename = |from: u64, to: u64| {
            let _top = caller.walk(b"/").unwrap();
            let between = [from, to].map(|ino| fs.open(ino).unwrap());
            native_namei::renaming(
                Some([&between[0], &between[1]]),
                || fs.rename(from, b"out", to, b"out", RenameMode::Replace, &|_, _, _, _| Ok(())),
                || true,
            )
            .unwrap();
        };
        // Within what it shows: nothing changes.
        rename(sub, stays);
        assert_eq!(ino(caller.walk(b"../../..")), Ok(sub));
        rename(stays, root);
        for path in [&b".."[..], b"../..", b"../../a", b"../low/.."] {
            assert_eq!(ino(caller.walk(path)), Err(ENOENT as u64), "{path:?}");
        }
        assert_eq!(ino(caller.walk(b".")), Ok(low));
        // Another directory of the mount is where it was.
        assert_eq!(caller.chdir(b"/b/stays").unwrap(), b"/b/stays");
        assert_eq!(caller.chdir(b"..").unwrap(), b"/b");
        drop(caller);
        unmount(at(b"/b"), 0).unwrap();
    }
}

// A process that is in the last directory of a long tree that is being removed keeps a few of
// those above it, so that no user can hold a tree of any size that is counted to nobody.
#[test]
fn a_removed_tree_is_not_kept_by_the_process_in_it() {
    for make in [Tree::new, breenfs as fn() -> Tree] {
        let tree = make();
        let dirs = chain(&tree, b"d", 100);
        let caller = Caller::new();
        let _ = caller.enter(dir(&tree, dirs[99]));
        for level in (50..100).rev() {
            let attrs = tree.fs.getattr(dirs[level - 1]).unwrap().attrs;
            // As rmdir(2) has looked it up.
            let _above = tree.fs.open(dirs[level - 1]).unwrap();
            let remove = Remove { directory: true, expected: dirs[level], owner: Kuid::ROOT, parent: attrs };
            tree.fs.remove(dirs[level - 1], b"d", remove).unwrap();
        }
        let up = |steps: usize| ino(caller.walk(&b"../".repeat(steps)));
        assert_eq!((ino(caller.walk(b".")), up(1), up(16)), (Ok(dirs[99]), Ok(dirs[98]), Ok(dirs[83])));
        assert_eq!(up(17), Err(ENOENT as u64));
    }
}

// pid_namespaces(7): below a `/proc` of a PID namespace, processes and threads go by their
// numbers there, and nothing else that is a number does. procfs itself gets the kernel's.
#[test]
fn a_proc_of_a_pid_namespace_names_processes_by_their_numbers_there() {
    use crate::process::{pid_ns::PidNs, user_ns::UserNs, ProcessId};
    let tree = Tree::new();
    let (proc, _, inner) = two_procs(&tree);
    let pids = PidNs::new(&PidNs::FIRST, UserNs::FIRST, 7000, None).unwrap();
    pids.enter(ProcessId::new(900), &[], &|_| false).unwrap();
    pids.enter(ProcessId::new(1), &[30], &|_| false).unwrap();
    *crate::namei_support::procfs::NUMBERED.lock().unwrap() = Some((inner, pids));
    let caller = Caller::new();
    let own = |path: &[u8]| resolve_from(path, false, None, &Credentials::kernel()).unwrap().virtual_path().map(String::from);
    assert_eq!(own(b"/a/proc/30/status").as_deref(), Some("/proc/1/status"));
    assert_eq!(own(b"/a/proc/30/task/30").as_deref(), Some("/proc/1/task/1"));
    assert_eq!(own(b"/a/proc/30/fd/3").as_deref(), Some("/proc/1/fd/3"));
    assert_eq!(own(b"/proc/1/task/1").as_deref(), Some("/proc/1/task/1"));
    assert_eq!(caller.chdir(b"/a/proc/30/task/30").unwrap(), b"/a/proc/30/task/30");
    assert_eq!(caller.chdir(b"/proc/1/task/1").unwrap(), b"/proc/1/task/1");
    *crate::namei_support::procfs::NUMBERED.lock().unwrap() = None;
    registry::unmount(proc, true).unwrap();
}
