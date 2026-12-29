//! A mount while its filesystem ends, as the machine stops, and while a system call uses it:
//! what others then do, with the order of the steps held by the filesystem itself.
use super::*;
use crate::fat_tests::{on_disk, unwritten, waiting};
use crate::vfs::{DirEnt, LinkCheck, NodeAttrs, NodeKind, RenameCheck, RenameMode, SetAttr, StatFs};
use std::sync::{atomic::{AtomicBool, AtomicU32, Ordering::SeqCst}, mpsc::channel, Mutex};
use std::time::Duration;

const LONG: Duration = Duration::from_secs(5);

/// A filesystem that first tells of each step of its end, and takes that for the answer when
/// it is an error.
struct Told {
    fs: Arc<dyn FileSystem>,
    /// On a loop device.
    stacked: bool,
    step: Box<dyn Fn(&str) -> Result<(), Errno> + Send + Sync>,
}

impl Told {
    fn new(fs: Arc<dyn FileSystem>, stacked: bool, step: impl Fn(&str) -> Result<(), Errno> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Told { fs, stacked, step: Box::new(step) })
    }
}

impl FileSystem for Told {
    fn sync(&self) -> Result<(), Errno> {
        (self.step)("sync")?;
        self.fs.sync()
    }
    fn shutdown(&self, name: &str, deadline: u64) -> Result<(), Errno> {
        (self.step)("shutdown")?;
        self.fs.shutdown(name, deadline)
    }
    fn unmounted(&self) {
        (self.step)("unmounted").unwrap();
        self.fs.unmounted()
    }
    fn stacked(&self) -> bool { self.stacked }
    fn unmountable(&self) -> bool { self.fs.unmountable() }
    fn failure(&self) -> Option<(&'static str, i32)> { self.fs.failure() }
    fn kind(&self) -> Result<&'static str, Errno> { self.fs.kind() }
    fn root(&self) -> Result<u64, Errno> { self.fs.root() }
    fn statfs(&self) -> Result<StatFs, Errno> { self.fs.statfs() }
    fn read_only(&self) -> Result<bool, Errno> { self.fs.read_only() }
    fn max_file_size(&self) -> Result<u64, Errno> { self.fs.max_file_size() }
    fn getattr(&self, ino: u64) -> Result<NodeAttrs, Errno> { self.fs.getattr(ino) }
    fn setattr(&self, ino: u64, attrs: SetAttr) -> Result<(), Errno> { self.fs.setattr(ino, attrs) }
    fn open(&self, ino: u64) -> Result<Arc<VNode>, Errno> { self.fs.open(ino) }
    fn lookup(&self, dir: u64, name: &[u8]) -> Result<u64, Errno> { self.fs.lookup(dir, name) }
    fn lookup_open(&self, dir: &VNode, name: &[u8]) -> Result<Arc<VNode>, Errno> { self.fs.lookup_open(dir, name) }
    fn touch(&self, node: &VNode, read: bool) { self.fs.touch(node, read) }
    fn parent(&self, dir: u64) -> Result<u64, Errno> { self.fs.parent(dir) }
    fn readdir(&self, dir: u64, cookie: u64, sink: &mut dyn FnMut(DirEnt, u64) -> Result<bool, Errno>) -> Result<u64, Errno> {
        self.fs.readdir(dir, cookie, sink)
    }
    fn create(&self, dir: u64, name: &[u8], node: NewNode<'_>) -> Result<u64, Errno> { self.fs.create(dir, name, node) }
    fn create_open(
        &self, dir: u64, name: &[u8], kind: NodeKind, check: &dyn Fn(NodeAttrs) -> Result<InodeAttrs, Errno>,
        prepare: &mut dyn FnMut(Arc<VNode>) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        self.fs.create_open(dir, name, kind, check, prepare)
    }
    fn link(&self, ino: u64, dir: u64, name: &[u8], check: &LinkCheck<'_>) -> Result<(), Errno> { self.fs.link(ino, dir, name, check) }
    fn remove(&self, dir: u64, name: &[u8], which: Remove) -> Result<(), Errno> { self.fs.remove(dir, name, which) }
    fn rename(
        &self, from_dir: u64, from: &[u8], to_dir: u64, to: &[u8], mode: RenameMode, check: &RenameCheck<'_>,
    ) -> Result<(), Errno> {
        self.fs.rename(from_dir, from, to_dir, to, mode, check)
    }
    fn readlink(&self, ino: u64) -> Result<Vec<u8>, Errno> { self.fs.readlink(ino) }
}

/// Defect: while one unmount wrote out what was dirty, another took the mount away, and the
/// first went on with a filesystem that was not there (a panic with ext2). The second one
/// waits, and what Debian says to the later of the two is EINVAL.
#[test]
fn the_later_of_two_unmounts_waits_and_finds_no_mount() {
    let tree = Tree::new();
    let id = registry::allocate_id().unwrap();
    let ((tell, reached), held) = (channel(), Arc::new(Mutex::new(())));
    let (syncs, inside) = (AtomicU32::new(0), Arc::new(AtomicBool::new(false)));
    let went_early = Arc::new(AtomicBool::new(false));
    let fs = Told::new(unwritten(id).0, false, {
        let (held, inside, went_early) = (held.clone(), inside.clone(), went_early.clone());
        move |step| {
            if step == "sync" && syncs.fetch_add(1, SeqCst) == 0 {
                inside.store(true, SeqCst);
                tell.send(()).unwrap();
                drop(held.lock());
                inside.store(false, SeqCst);
            }
            if step == "unmounted" && inside.load(SeqCst) {
                went_early.store(true, SeqCst);
            }
            Ok(())
        }
    });
    on_name(&tree, b"a", id, fs);
    let hold = held.lock().unwrap();
    let first = std::thread::spawn(move || unmount(id, 0));
    reached.recv_timeout(LONG).unwrap();
    let (tell, said) = channel();
    let second = std::thread::spawn(move || tell.send(unmount(id, 0)).unwrap());
    let early = said.recv_timeout(Duration::from_millis(100));
    drop(hold);
    let answers = [first.join().unwrap(), early.or_else(|_| said.recv_timeout(LONG)).unwrap()];
    second.join().unwrap();
    assert!(!went_early.load(SeqCst), "the filesystem ended while the other unmount wrote");
    assert!(answers.contains(&Ok(())) && answers.contains(&Err(Errno(EINVAL))), "{answers:?}");
}

/// Defect: whoever changed or copied a mount namespace waited for each filesystem in it that
/// was ending, and so did the one who was to thaw what that filesystem waited for.
#[test]
fn nobody_waits_for_an_ending_mount_that_he_does_not_name() {
    let tree = Tree::new();
    let id = registry::allocate_id().unwrap();
    let (fs, gate) = waiting(id);
    on_name(&tree, b"a", id, fs);
    let other = tree.tmpfs(b"b", RW, b"");
    let (_, node) = root_of(other);
    *gate.0.lock().unwrap() = 1;
    let ending = std::thread::spawn(move || unmount(id, 0));
    until_it_ends(&gate, id);
    let place = tree.at_root(b"a b");
    let (tell, done) = channel();
    let beside = std::thread::spawn(move || {
        let copy = Copy::new();
        tell.send("a copy of the namespace").unwrap();
        mount_ops::bind(other, node, place, false).unwrap();
        tell.send("a bind").unwrap();
        unmount(other, MNT_DETACH).unwrap();
        tell.send("a lazy unmount").unwrap();
        drop(copy);
        tell.send("the end of a namespace").unwrap();
    });
    let steps = ["a copy of the namespace", "a bind", "a lazy unmount", "the end of a namespace"];
    let went = steps.map(|_| done.recv_timeout(LONG));
    go(&gate, 0);
    assert_eq!(ending.join().unwrap(), Ok(()));
    beside.join().unwrap();
    assert_eq!(went, steps.map(Ok));
}

/// Defect: the one thread that clears the detached mounts ended the filesystems itself, unless
/// they were on a loop device, and one disk kept all the others from ending.
#[test]
fn a_detached_filesystem_ends_in_a_thread_of_its_own() {
    let tree = Tree::new();
    let id = registry::allocate_id().unwrap();
    let (fs, disk) = unwritten(id);
    on_name(&tree, b"a", id, fs);
    let user = registry::pin(id).unwrap();
    assert_eq!(unmount(id, MNT_DETACH), Ok(()));
    assert_eq!((unmount::end_idle(), unmount::kernel::APART.take(), on_disk(&disk)), (None, vec![], None));
    drop(user);
    assert_eq!((unmount::end_idle(), unmount::kernel::APART.take()), (None, vec![id]));
    assert_eq!(on_disk(&disk).as_deref(), Some(&b"some bytes"[..]));
}

/// Defect: a filesystem was stopped by the number of its first mount, and one whose first
/// mount went at that moment, while a bind of it stayed, was passed over with what it had not
/// written. Here that mount goes before each of the steps of a shutdown in turn.
#[test]
fn a_shutdown_stops_a_filesystem_whichever_of_its_mounts_goes() {
    for stacked in [true, false] {
        for step in 1.. {
            let tree = Tree::new();
            let id = registry::allocate_id().unwrap();
            let (fs, disk) = unwritten(id);
            on_name(&tree, b"a", id, Told::new(fs, stacked, |_| Ok(())));
            let (_, node) = root_of(id);
            mount_ops::bind(id, node, tree.at_root(b"b"), false).unwrap();
            registry::acquisition_test::before(step, Box::new(move || unmount(id, MNT_DETACH).unwrap()));
            unmount::shutdown().unwrap();
            let over = registry::acquisition_test::withdraw();
            assert_eq!(on_disk(&disk).as_deref(), Some(&b"some bytes"[..]), "it went before step {step}");
            assert_eq!(unmount::kernel::LOST.take(), []);
            if over {
                assert!(step > 1);
                break;
            }
        }
    }
}

/// Defect: a mount that was moved or made on the root of one that was ending went with it, and
/// no name led to it. Nothing new comes there, with the answer that Debian gives for a mount
/// that has gone.
#[test]
fn nothing_is_put_on_a_mount_that_is_ending() {
    let tree = Tree::new();
    let id = registry::allocate_id().unwrap();
    let (fs, gate) = waiting(id);
    on_name(&tree, b"a", id, fs);
    let other = tree.tmpfs(b"b", RW, b"");
    let (_, node) = root_of(other);
    let on = registry::root_inode(id).map(|ino| (id, ino)).unwrap();
    let place = move || Place { path: b"/a".to_vec(), cover: on, parent: on, custody: Arc::new(()), claim: None, on: None };
    *gate.0.lock().unwrap() = 1;
    let ending = std::thread::spawn(move || unmount(id, 0));
    until_it_ends(&gate, id);
    let (tell, said) = channel();
    let putting = std::thread::spawn(move || {
        tell.send(mount_ops::move_mount(other, place())).unwrap();
        tell.send(mount_ops::bind(other, node, place(), false)).unwrap();
        tell.send(mount_ops::new_tmpfs(place(), b"t".to_vec(), RW, b"", &Credentials::kernel())).unwrap();
    });
    let answers = [(); 3].map(|()| said.recv_timeout(LONG));
    go(&gate, 0);
    assert_eq!(ending.join().unwrap(), Ok(()));
    putting.join().unwrap();
    assert_eq!(answers, [Ok(Err(Errno(ENOENT))); 3]);
    assert_eq!((walk(0, b"/b").unwrap().0, walk(0, b"/a").unwrap().0), (other, tree.root));
}

/// Defect: a place on a mount that a lazy unmount took its name was EINVAL, as one of another
/// namespace is. Debian says ENOENT to a mount, a bind, and a move onto it.
#[test]
fn a_place_on_a_detached_mount_is_not_there() {
    let tree = Tree::new();
    let id = tree.tmpfs(b"a", RW, b"");
    let _working_directory = registry::pin(id).unwrap();
    assert_eq!((registry::takes_mounts(id, 0), registry::takes_mounts(id, 1)), (Ok(()), Err(Errno(EINVAL))));
    assert_eq!(unmount(id, MNT_DETACH), Ok(()));
    assert_eq!(registry::takes_mounts(id, 0), Err(Errno(ENOENT)));
}

/// Defect: a shutdown passed over a filesystem on a loop device that said EIO, in silence. One
/// error is tried again, and what a disk still refuses is told, while the others are written.
#[test]
fn a_shutdown_tries_again_and_tells_what_a_disk_refuses() {
    let tree = Tree::new();
    let [passes, stays] = [(); 2].map(|()| registry::allocate_id().unwrap());
    let ((written, disk), asked) = (unwritten(passes), AtomicU32::new(0));
    on_name(&tree, b"a", passes, Told::new(written, true, move |step| {
        if step == "shutdown" && asked.fetch_add(1, SeqCst) < 2 { Err(Errno(EAGAIN)) } else { Ok(()) }
    }));
    let (refused, unwritten_disk) = unwritten(stays);
    on_name(&tree, b"b", stays, Told::new(refused, true, |step| if step == "shutdown" { Err(Errno(EIO)) } else { Ok(()) }));
    unmount::kernel::PAUSES.set(2);
    assert_eq!(unmount::shutdown(), Ok(()));
    assert_eq!(on_disk(&disk).as_deref(), Some(&b"some bytes"[..]));
    assert_eq!(on_disk(&unwritten_disk), None);
    assert_eq!(unmount::kernel::LOST.take(), [("/b".to_string(), EIO)]);
}

/// Defect: a call that had found a file of a daemon's held the daemon and not the mount, so an
/// unmount cut the call off, and one that had made its directory said ENOTCONN. What the walk
/// found keeps the mount as an open file does.
#[test]
fn a_call_on_a_daemons_file_keeps_its_mount() {
    let tree = Tree::new();
    let id = daemon_mount(tree.at_root(b"a"));
    let found = resolve_from(b"/a/child", true, None, &Credentials::kernel()).unwrap();
    assert!(matches!(found.target, Target::User { mount, node, .. } if (mount, node) == (id as u64, 2)));
    let served_no_more = || unmount::kernel::SERVED_NO_MORE.with_borrow(|ended| ended.clone());
    assert_eq!(unmount(id, 0), Err(Errno(EBUSY)));
    assert_eq!(unmount(id, MNT_DETACH), Ok(()));
    assert_eq!((unmount::end_idle(), served_no_more()), (None, vec![]));
    drop(found);
    assert_eq!((unmount::end_idle(), served_no_more()), (None, vec![id as u64]));
}
