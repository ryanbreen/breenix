//! A mount while its filesystem ends, as the machine stops, and while a system call uses it:
//! what others then do, with the order of the steps held by the filesystem itself.
use super::*;
use crate::boot_mount_tests::cut_over;
use crate::fat_tests::{on_disk, unwritten, waiting};
use crate::vfs::{DirEnt, LinkCheck, NodeAttrs, NodeKind, RenameCheck, RenameMode, SetAttr, StatFs};
use std::sync::{atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::SeqCst}, mpsc::channel, Mutex};
use std::time::Duration;

/// How long a hang takes to fail, on a machine with much other work too.
const LONG: Duration = Duration::from_secs(60);

/// A filesystem that first tells of each step of its end, and takes that for the answer when
/// it is an error. It tells too that a list of mounts asks it for its state.
struct Told {
    fs: Arc<dyn FileSystem>,
    /// On a loop device.
    stacked: bool,
    step: Box<dyn Fn(&str) -> Result<(), Errno> + Send + Sync>,
    /// The end of the time that it was given to stop.
    deadline: AtomicU64,
}

impl Told {
    fn new(fs: Arc<dyn FileSystem>, stacked: bool, step: impl Fn(&str) -> Result<(), Errno> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Told { fs, stacked, step: Box::new(step), deadline: AtomicU64::new(0) })
    }
}

impl FileSystem for Told {
    fn sync(&self) -> Result<(), Errno> {
        (self.step)("sync")?;
        self.fs.sync()
    }
    fn shutdown(&self, name: &str, deadline: u64) -> Result<(), Errno> {
        self.deadline.store(deadline, SeqCst);
        (self.step)("shutdown")?;
        self.fs.shutdown(name, deadline)
    }
    fn unmounted(&self) {
        (self.step)("unmounted").unwrap();
        self.fs.unmounted()
    }
    fn stacked(&self) -> bool { self.stacked }
    fn unmountable(&self) -> bool { self.fs.unmountable() }
    fn failure(&self) -> Option<(&'static str, i32)> {
        (self.step)("failure").unwrap();
        self.fs.failure()
    }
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

/// A mount on a slave goes with the one that is in the same place on its master, and can be another
/// filesystem's last: that one ends with all its data written.
#[test]
fn a_filesystem_that_goes_along_with_another_mount_is_written() {
    let tree = Tree::new();
    let master = tree.tmpfs(b"a", RW, b"");
    let (fs, node) = root_of(master);
    let top = node.ino;
    directory(fs.as_ref(), top, b"x");
    registry::set_propagation(master, false, Kind::Shared).unwrap();
    let slave = mount_ops::bind(master, node, tree.at_root(b"b"), false).unwrap();
    registry::set_propagation(slave, false, Kind::Slave).unwrap();
    let place = |on, path: &[u8]| tree.place(on, top, b"x", path);
    let scratch = || b"scratch".to_vec();
    let first = mount_ops::new_tmpfs(place(master, b"/a/x"), scratch(), RW, b"", &Credentials::kernel()).unwrap();
    unmount(at(b"/b/x"), 0).unwrap();
    let id = registry::allocate_id().unwrap();
    let (disk_fs, disk) = unwritten(id);
    let Place { path, cover, parent, custody, claim, .. } = place(slave, b"/b/x");
    let root = disk_fs.root().unwrap();
    let mut entry = registry::MountPoint::new(id, path, "vfat", RW, registry::Backend::Fs(disk_fs), root, cover, parent).unwrap();
    entry.custody = custody;
    registry::register(entry).unwrap();
    drop(claim);
    let user = registry::pin(id).unwrap();
    assert_eq!(unmount(first, 0), Err(Errno(EBUSY)));
    drop(user);
    assert_eq!(unmount(first, 0), Ok(()));
    assert_eq!(registry::space_of(first), None);
    assert_eq!((unmount::end_idle(), unmount::kernel::APART.take(), registry::space_of(id)), (None, vec![id], None));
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
    let place = move || Place { path: b"/a".to_vec(), cover: Some(on), parent: Some(on), custody: Some(Arc::new(())), claim: None, on: None };
    *gate.0.lock().unwrap() = 1;
    let ending = std::thread::spawn(move || unmount(id, 0));
    until_it_ends(&gate, id);
    let (tell, said) = channel();
    let putting = std::thread::spawn(move || {
        tell.send(mount_ops::move_mount(other, place())).unwrap();
        tell.send(mount_ops::bind(other, node, place(), false).map(drop)).unwrap();
        tell.send(mount_ops::new_tmpfs(place(), b"t".to_vec(), RW, b"", &Credentials::kernel()).map(drop)).unwrap();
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

/// Defect: a shutdown passed over a filesystem on a loop device that said EIO, in silence. An
/// error that may pass is tried again, however often it comes, and what a disk still refuses is
/// told, while the others are written.
#[test]
fn a_shutdown_tries_again_and_tells_what_a_disk_refuses() {
    let tree = Tree::new();
    let [passes, stays] = [(); 2].map(|()| registry::allocate_id().unwrap());
    let ((written, disk), asked) = (unwritten(passes), AtomicU32::new(0));
    on_name(&tree, b"a", passes, Told::new(written, true, move |step| {
        if step == "shutdown" && asked.fetch_add(1, SeqCst) < 50 { Err(Errno(EAGAIN)) } else { Ok(()) }
    }));
    let (refused, unwritten_disk) = unwritten(stays);
    on_name(&tree, b"b", stays, Told::new(refused, true, |step| if step == "shutdown" { Err(Errno(EIO)) } else { Ok(()) }));
    unmount::kernel::PAUSES.store(50, SeqCst);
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

/// Defect: a walk used the mount that it ended in, and only from its end on. An unmount took a
/// daemon's mount away while the daemon had a lookup of that walk, which then found what the
/// mount had covered.
#[test]
fn a_walk_uses_a_mount_from_its_first_question_on() {
    use crate::namei_support::ufs::path::ASKED;
    let tree = Tree::new();
    let id = daemon_mount(tree.at_root(b"a"));
    for (flags, answer) in [(0, Err(Errno(EBUSY))), (MNT_DETACH, Ok(()))] {
        let said = Arc::new(Mutex::new(Vec::new()));
        ASKED.set(Some(Box::new({
            let said = said.clone();
            move |question| {
                if said.lock().unwrap().is_empty() {
                    let answer = unmount(id, flags);
                    said.lock().unwrap().push((question.to_string(), answer));
                    unmount::end_idle();
                }
                assert!(unmount::kernel::SERVED_NO_MORE.with_borrow(Vec::is_empty), "it ended during the walk");
            }
        })));
        let found = resolve_from(b"/a/child", true, None, &Credentials::kernel()).unwrap();
        ASKED.set(None);
        assert_eq!(*said.lock().unwrap(), [("getattr".to_string(), answer)]);
        // The table changed under the walk, which then began again and found the name gone.
        assert_eq!(matches!(found.target, Target::User { node: 2, .. }), flags == 0);
        assert_eq!(matches!(found.target, Target::Absent { mount, .. } if mount.0 == tree.root), flags != 0);
    }
    unmount::end_idle();
    assert_eq!(unmount::kernel::SERVED_NO_MORE.take(), [id as u64]);
}

/// What the end of a mount releases.
struct Then(Box<dyn Fn() + Send + Sync>);

impl Drop for Then {
    fn drop(&mut self) {
        (self.0)()
    }
}

/// Defect: of two mounts of one filesystem that were unmounted at once, the one that had left
/// the table counted as a use of the filesystem until its last part was released, and nothing
/// told of that end: the unmount of the other slept for good.
#[test]
fn a_mount_that_has_gone_does_not_use_its_filesystem() {
    let tree = Tree::new();
    let id = registry::allocate_id().unwrap();
    let (fs, disk) = unwritten(id);
    on_name(&tree, b"a", id, fs);
    let (_, node) = root_of(id);
    let (tell, said) = channel();
    let said = Mutex::new(said);
    let last = move || {
        let tell = tell.clone();
        std::thread::spawn(move || tell.send(unmount(id, 0)));
        assert_eq!(said.lock().unwrap().recv_timeout(LONG), Ok(Ok(())));
    };
    let place = Place { custody: Some(Arc::new(Then(Box::new(last)))), ..tree.at_root(b"b") };
    mount_ops::bind(id, node, place, false).unwrap();
    assert_eq!(unmount(at(b"/b"), 0), Ok(()));
    assert_eq!(on_disk(&disk).as_deref(), Some(&b"some bytes"[..]));
}

/// The kernel's last use of a filesystem tells of its end whoever was told that there is one,
/// and nobody else is woken.
#[test]
fn the_last_use_of_a_filesystem_wakes_who_was_told_of_it() {
    let tree = Tree::new();
    let id = registry::allocate_id().unwrap();
    on_name(&tree, b"a", id, unwritten(id).0);
    let woken = || unmount::kernel::UNUSED.swap(0, SeqCst);
    woken();
    let first = registry::filesystem(id).unwrap();
    drop(first.clone());
    assert_eq!(woken(), 0);
    assert!(registry::is_held_up(id));
    let second = first.clone();
    drop(first);
    assert_eq!((woken(), registry::is_held_up(id)), (0, true));
    drop(second);
    assert_eq!((woken(), registry::is_held_up(id)), (1, false));
    drop(registry::filesystem(id).unwrap());
    assert_eq!(woken(), 0);
}

/// Defect: a shutdown asked whether a filesystem was ending, and listed those that were not in
/// a second look. One that the thread for detached mounts took in between was in neither, and
/// what its file was on stopped before it had written. Here that thread runs before each of the
/// steps of a shutdown in turn, and has a slow disk.
#[test]
fn a_shutdown_waits_for_what_ends_already_and_nobody_ends_anything_after_it() {
    for step in 1.. {
        let tree = Tree::new();
        let [below, above] = [(); 2].map(|()| registry::allocate_id().unwrap());
        let other = tree.tmpfs(b"a b", RW, b"");
        let (fs, disk) = unwritten(above);
        let said = Arc::new(Mutex::new(Vec::new()));
        on_name(&tree, b"a", below, Told::new(unwritten(below).0, false, {
            let (said, disk) = (said.clone(), disk.clone());
            move |step| {
                if step == "shutdown" {
                    said.lock().unwrap().push((on_disk(&disk).is_some(), unmount(other, 0)));
                }
                Ok(())
            }
        }));
        on_name(&tree, b"b", above, Told::new(fs, true, |step| {
            if step == "sync" { std::thread::sleep(Duration::from_millis(20)) }
            Ok(())
        }));
        *unmount::kernel::FILES_ON.lock().unwrap() = vec![(above, below)];
        let user = registry::pin(above).unwrap();
        unmount(above, MNT_DETACH).unwrap();
        drop(user);
        let (tell, clearing) = channel();
        registry::acquisition_test::before(step, Box::new(move || {
            let clears = std::thread::spawn(unmount::end_idle);
            while !clears.is_finished() && !registry::is_ending(above) {
                std::thread::yield_now();
            }
            tell.send(clears).unwrap();
        }));
        unmount::shutdown().unwrap();
        let over = registry::acquisition_test::withdraw();
        assert_eq!(*said.lock().unwrap(), [(true, Err(Errno(EBUSY)))], "the thread ran before step {step}");
        assert_eq!(unmount::kernel::LOST.take(), []);
        if over {
            assert!(step > 1);
            break;
        }
        clearing.recv().unwrap().join().unwrap();
    }
}

/// Wait for the end of the filesystem that says how many had come to theirs when it was asked.
fn is_over(asked: &Mutex<std::sync::mpsc::Receiver<u32>>) -> bool {
    let Ok(before) = asked.lock().unwrap().recv_timeout(LONG) else { return false };
    while unmount::kernel::ENDED.load(SeqCst) == before {
        std::thread::yield_now();
    }
    true
}

/// Defect: the disks shared one time as the machine stopped, and one after another: a disk that
/// took all of it left none to the next, whose data was lost although it would have taken it.
#[test]
fn a_slow_disk_takes_no_time_from_another_as_the_machine_stops() {
    let tree = Tree::new();
    let [beside, below, slow] = [(); 3].map(|()| registry::allocate_id().unwrap());
    let ((tell, asked), (go_on, gate)) = (channel(), channel::<()>());
    let (asked, gate) = (Mutex::new(asked), Mutex::new(gate));
    let (fs, disk) = unwritten(beside);
    let healthy = Told::new(fs, false, move |step| {
        if step == "shutdown" { tell.send(unmount::kernel::ENDED.load(SeqCst)).unwrap() }
        Ok(())
    });
    on_name(&tree, b"a", beside, healthy.clone());
    let (fs, disk_below) = unwritten(below);
    let lower = Told::new(fs, false, |_| Ok(()));
    on_name(&tree, b"b", below, lower.clone());
    let early = Arc::new(AtomicBool::new(false));
    on_name(&tree, b"a b", slow, Told::new(unwritten(slow).0, true, {
        let (lower, early) = (lower.clone(), early.clone());
        move |step| {
            if step == "shutdown" {
                // The other one is asked while this one stops, and this one's time runs out.
                let beside = is_over(&asked);
                early.store(!beside || lower.deadline.load(SeqCst) != 0, SeqCst);
                unmount::kernel::CLOCK.fetch_add(60_000_000_000, SeqCst);
                let _ = gate.lock().unwrap().recv_timeout(LONG);
            }
            Ok(())
        }
    }));
    *unmount::kernel::FILES_ON.lock().unwrap() = vec![(slow, below)];
    let began = unmount::kernel::CLOCK.load(SeqCst);
    unmount::shutdown().unwrap();
    assert!(!early.load(SeqCst), "one was not asked beside it, or the one below before its time was over");
    assert_eq!(unmount::kernel::LOST.take(), [("/a b".to_string(), ETIMEDOUT)]);
    let seconds = |told: &Told| (told.deadline.load(SeqCst) - began) / 1_000_000_000;
    assert_eq!((seconds(&healthy), seconds(&lower)), (10, 70));
    for disk in [disk, disk_below] {
        assert_eq!(on_disk(&disk).as_deref(), Some(&b"some bytes"[..]));
    }
    go_on.send(()).unwrap();
    while registry::is_held_up(slow) {
        std::thread::yield_now();
    }
}

/// Defect: sync(2) had a use of every filesystem while it waited for the first of them, which
/// can be frozen, and an unmount of another waited for that: also that of who was to thaw it.
#[test]
fn a_sync_that_waits_for_one_filesystem_keeps_no_other() {
    for first in [true, false] {
        let tree = Tree::new();
        let mut ids = [(); 2].map(|()| registry::allocate_id().unwrap());
        if !first {
            ids.reverse();
        }
        let [waits, other] = ids;
        let said = Arc::new(Mutex::new(None));
        on_name(&tree, b"a", waits, Told::new(unwritten(waits).0, false, {
            let said = said.clone();
            move |step| {
                if step == "sync" && said.lock().unwrap().is_none() {
                    let (tell, done) = channel();
                    std::thread::spawn(move || tell.send(unmount(other, 0)));
                    *said.lock().unwrap() = Some(done.recv_timeout(LONG));
                }
                Ok(())
            }
        }));
        on_name(&tree, b"b", other, unwritten(other).0);
        assert_eq!(registry::each_filesystem(|one| one.fs.sync()), Ok(()));
        assert_eq!(said.lock().unwrap().take(), Some(Ok(Ok(()))));
    }
}

/// Defect: a list of mounts had a use of every filesystem while it asked one of them for its
/// state, and the unmount of another waited for that.
#[test]
fn a_list_of_mounts_that_waits_for_one_filesystem_keeps_no_other() {
    let lists: [fn() -> Result<Vec<u8>, Errno>; 2] = [|| registry::mounts_text(0, b"/"), || mount_ops::info(0, b"/")];
    for list in lists {
        for first in [true, false] {
            let tree = Tree::new();
            let [waits, other] = [(); 2].map(|()| registry::allocate_id().unwrap());
            if !first {
                on_name(&tree, b"b", other, unwritten(other).0);
            }
            let said = Arc::new(Mutex::new(None));
            on_name(&tree, b"a", waits, Told::new(unwritten(waits).0, false, {
                let said = said.clone();
                move |step| {
                    if step == "failure" && said.lock().unwrap().is_none() {
                        let (tell, done) = channel();
                        std::thread::spawn(move || tell.send(unmount(other, 0)));
                        *said.lock().unwrap() = Some(done.recv_timeout(LONG));
                    }
                    Ok(())
                }
            }));
            if first {
                on_name(&tree, b"b", other, unwritten(other).0);
            }
            let text = String::from_utf8(list().unwrap()).unwrap();
            assert_eq!(said.lock().unwrap().take(), Some(Ok(Ok(()))));
            // The one that went is passed over, unless its line was there already.
            assert_eq!((text.contains(" /a "), text.contains(" /b ")), (true, !first), "{text}");
        }
    }
}

/// Defect: a list of mounts asked a filesystem for its options under the lock that it has
/// while its disk works. They are words that are read without it.
#[test]
fn a_list_of_mounts_waits_for_no_disk() {
    let tree = Tree::new();
    let id = registry::allocate_id().unwrap();
    let (fs, gate) = waiting(id);
    on_name(&tree, b"a", id, fs.clone());
    *gate.0.lock().unwrap() = 1;
    let syncing = std::thread::spawn(move || fs.sync());
    stopped(&gate);
    let (tell, listed) = channel();
    let reading = std::thread::spawn(move || {
        tell.send(registry::mounts_text(0, b"/")).unwrap();
        tell.send(mount_ops::info(0, b"/")).unwrap();
    });
    let texts = [(); 2].map(|()| listed.recv_timeout(LONG));
    go(&gate, 0);
    syncing.join().unwrap().unwrap();
    reading.join().unwrap();
    for text in texts {
        let text = String::from_utf8(text.expect("it waited for the disk").unwrap()).unwrap();
        assert!(text.contains(" /a "), "{text}");
    }
}

/// Defect: a volume that shows a read-only generation at `/` and its writer below was two
/// filesystems. The thaw of a shutdown went to the generation, which refused it, so the last
/// data of a loop device on the frozen writer had no way to its file. Without `/root` the
/// writer was listed as itself too, and stopped before that data came.
#[test]
fn a_shutdown_takes_a_generation_and_its_writer_for_one_filesystem() {
    use crate::vfs::{WriteAt, WriteReq};
    for (root_mounted, frozen, known) in [(true, true, true), (false, false, true), (false, true, true), (false, true, false)] {
        let _registry = TEST_MOUNTS.lock();
        let (generation, writer_id) = cut_over();
        let writer = registry::filesystem(registry::find_mount("/var").unwrap()).unwrap();
        if !root_mounted {
            assert_eq!(unmount(registry::find_mount("/root").unwrap(), 0), Ok(()));
        }
        let above = registry::allocate_id().unwrap();
        let (fs, disk) = unwritten(above);
        // Its last data goes to its file on the writer.
        let said = Arc::new(Mutex::new(Vec::new()));
        let fs = Told::new(fs, true, {
            let (writer, said) = (writer.clone(), said.clone());
            move |step| {
                if step == "shutdown" {
                    let thawed = writer.thaw() == Err(Errno(EINVAL));
                    let attrs = InodeAttrs::new(0o600, 0, 0);
                    let to_file = writer.create(writer.root().unwrap(), b"image", NewNode::Regular { attrs }).and_then(|ino| {
                        let at = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
                        writer.write(&*writer.open(ino)?, at, b"the last data").map_err(|error| error.errno())
                    });
                    said.lock().unwrap().push((thawed, to_file.map(|_| ())));
                }
                Ok(())
            }
        });
        let view = registry::filesystem(generation).unwrap();
        let root = view.root().unwrap();
        let cover = (generation, view.lookup(root, b"home").unwrap());
        let entry = registry::MountPoint::new(
            above, b"/home".to_vec(), "vfat", RW, registry::Backend::Fs(fs), crate::fat_tests::ROOT, Some(cover), Some((generation, root)),
        ).unwrap();
        registry::register(entry).unwrap();
        drop(view);
        assert_eq!(crate::statfs_support::storages(), [generation, above], "a volume is one filesystem");
        *unmount::kernel::FILES_ON.lock().unwrap() = if known { vec![(above, writer_id)] } else { vec![] };
        if frozen {
            writer.freeze().unwrap();
        }
        assert_eq!(unmount::shutdown(), Ok(()));
        assert_eq!(*said.lock().unwrap(), [(true, Ok(()))], "/root mounted: {root_mounted}, frozen: {frozen}");
        assert_eq!(unmount::kernel::LOST.take(), []);
        assert_eq!(on_disk(&disk).as_deref(), Some(&b"some bytes"[..]));
        // The writer has stopped, after that.
        let attrs = InodeAttrs::new(0o600, 0, 0);
        assert!(writer.create(writer.root().unwrap(), b"late", NewNode::Regular { attrs }).is_err());
    }
}

/// A volume that is still at `/` does not end with the last of its writable binds.
#[test]
fn the_last_writable_bind_leaves_the_volume_running() {
    let _registry = TEST_MOUNTS.lock();
    let (generation, _) = cut_over();
    let writer = registry::filesystem(registry::find_mount("/var").unwrap()).unwrap();
    for name in ["/root", "/etc", "/var", "/opt", "/srv", "/tmp", "/run"] {
        assert_eq!(unmount(registry::find_mount(name).unwrap(), 0), Ok(()), "{name}");
    }
    let attrs = InodeAttrs::new(0o600, 0, 0);
    writer.create(writer.root().unwrap(), b"after", NewNode::Regular { attrs }).unwrap();
    assert_eq!(crate::statfs_support::storages(), [generation]);
    drop(writer);
}

/// Defect: a shutdown without the memory for a thread stopped that filesystem itself, and a
/// disk that never answered kept the machine and all other disks. The thread is asked for again.
#[test]
fn a_shutdown_without_a_thread_does_not_wait_for_a_disk() {
    crate::in_own_process(module_path!(), "a_shutdown_without_a_thread_does_not_wait_for_a_disk", a_shutdown_without_a_thread);
}

fn a_shutdown_without_a_thread() {
    let tree = Tree::new();
    let [hangs, beside] = [(); 2].map(|()| registry::allocate_id().unwrap());
    let ((tell, asked), (go_on, gate)) = (channel(), channel::<()>());
    let (asked, gate) = (Mutex::new(asked), Mutex::new(gate));
    let coordinator = std::thread::current().id();
    let early = Arc::new(AtomicBool::new(false));
    on_name(&tree, b"a", hangs, Told::new(unwritten(hangs).0, false, {
        let early = early.clone();
        move |step| {
            if step == "shutdown" {
                let beside = asked.lock().unwrap().recv_timeout(LONG).is_ok();
                // That one and `/` have all the time they need: only this one's is over.
                let since = std::time::Instant::now();
                while unmount::kernel::ENDED.load(SeqCst) < 2 && since.elapsed() < LONG {
                    std::thread::yield_now();
                }
                early.store(!beside || std::thread::current().id() == coordinator, SeqCst);
                unmount::kernel::CLOCK.fetch_add(60_000_000_000, SeqCst);
                let _ = gate.lock().unwrap().recv_timeout(LONG);
            }
            Ok(())
        }
    }));
    let (fs, disk) = unwritten(beside);
    on_name(&tree, b"b", beside, Told::new(fs, false, move |step| {
        if step == "shutdown" { tell.send(()).unwrap() }
        Ok(())
    }));
    unmount::kernel::NO_THREADS.store(1, SeqCst);
    unmount::shutdown().unwrap();
    assert!(!early.load(SeqCst), "it was stopped by the shutdown's own thread, or the other one was not asked");
    assert_eq!(unmount::kernel::LOST.take(), [("/a".to_string(), ETIMEDOUT)]);
    assert_eq!(on_disk(&disk).as_deref(), Some(&b"some bytes"[..]));
    go_on.send(()).unwrap();
    while registry::is_held_up(hangs) {
        std::thread::yield_now();
    }
}

/// The same when there is no thread at all: its time ends it, and it is told as lost.
#[test]
fn a_shutdown_that_gets_no_thread_goes_on_when_the_time_is_over() {
    let tree = Tree::new();
    let id = registry::allocate_id().unwrap();
    let asked = Arc::new(AtomicBool::new(false));
    on_name(&tree, b"a", id, Told::new(unwritten(id).0, false, {
        let asked = asked.clone();
        move |step| {
            asked.fetch_or(step == "shutdown", SeqCst);
            Ok(())
        }
    }));
    unmount::kernel::NO_THREADS.store(u32::MAX, SeqCst);
    let late = std::thread::spawn(|| {
        while unmount::kernel::NO_THREADS.load(SeqCst) > u32::MAX - 100 {
            std::thread::yield_now();
        }
        unmount::kernel::CLOCK.fetch_add(10_000_000_000, SeqCst);
    });
    let answer = unmount::shutdown();
    unmount::kernel::NO_THREADS.store(0, SeqCst);
    late.join().unwrap();
    assert_eq!((answer, asked.load(SeqCst)), (Ok(()), false));
    let lost = unmount::kernel::LOST.take();
    assert!(lost.contains(&("/a".to_string(), ETIMEDOUT)), "{lost:?}");
}
