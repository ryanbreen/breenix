//! A volume stays writable when memory is full.
//!
//! Each case runs one edit on a fresh journalled mount whose decoded nodes are
//! never cached, so that each tree walk reads and decodes, as after the page
//! daemon has taken the caches back. The edit's Nth memory request is refused,
//! alone or with the ones after it. The edit must then have happened whole, or
//! have answered ENOMEM with nothing changed; the volume must be writable; the
//! next edit and the next commit must work; and `breenfs-check` must find no
//! fault in what the disk holds.
//!
//! `nomem_latch.rs` sweeps an unjournalled mount with warm caches, where no
//! edit settles the front end's deferred changes, and so did not show that a
//! refusal in that settling latched the mount read-only.
use super::*;
use super::dirty_heap_bound::{sweep_window, unswept};
use super::fill_interface::YieldWait;
use super::super::{node_cache::test_ram, preempt::context::{self, Event}};
use crate::fs::attrs::posix_acl::{self, GROUP_OBJ, MASK, OTHER, USER, USER_OBJ};
use alloc::{collections::BTreeMap, format, string::String, vec};
use std::{cell::RefCell, rc::Rc, sync::{atomic::AtomicU64 as HostCounter, Mutex as HostMutex, OnceLock}};

const ROOT_DIR: u64 = 2;
const PAGE: u64 = BLOCK_SIZE as u64;
/// Files enough that the file tree has an internal root over many leaves.
const FILES: usize = 400;
/// A refusal that lasts: the Nth request and the ones after it.
const LASTING: usize = 64;
/// A run refuses one request in `STRIDE`, from one that differs by the edit and
/// the state: what settles the front end is the same for most edits, so
/// together they refuse most of its requests, and each in the pre-merge tier.
/// BREENFS_FULL_MEMORY_EACH=1 refuses every request of every edit, which takes
/// about 30 processor minutes.
const STRIDE: usize = if cfg!(premerge) { 16 } else { 64 };
type Fs = BreenFs<YieldWait>;

/// The blocks a case wrote, over an image all cases share.
struct Disk {
    base: Arc<Vec<u8>>,
    written: HostMutex<BTreeMap<u64, Vec<u8>>>,
}
impl Disk {
    fn over(base: Arc<Vec<u8>>) -> Arc<Self> {
        Arc::new(Self { base, written: HostMutex::new(BTreeMap::new()) })
    }
    fn image(&self) -> Vec<u8> {
        let mut bytes = self.base.to_vec();
        for (&block, data) in self.written.lock().unwrap().iter() {
            bytes[block as usize * BLOCK_SIZE..][..BLOCK_SIZE].copy_from_slice(data);
        }
        bytes
    }
}
impl BlockDevice for Disk {
    fn block_size(&self) -> usize { BLOCK_SIZE }
    fn num_blocks(&self) -> u64 { (self.base.len() / BLOCK_SIZE) as u64 }
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        let written = self.written.lock().unwrap();
        for (i, page) in bytes.chunks_mut(BLOCK_SIZE).enumerate() {
            let at = (block as usize + i) * BLOCK_SIZE;
            page.copy_from_slice(written.get(&(block + i as u64)).map_or(&self.base[at..at + BLOCK_SIZE], |data| data));
        }
        Ok(())
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        // The disk's own memory is not the kernel's.
        unswept(|| {
            let mut written = self.written.lock().unwrap();
            for (i, page) in bytes.chunks(BLOCK_SIZE).enumerate() {
                written.insert(block + i as u64, page.to_vec());
            }
        });
        Ok(())
    }
    fn flush(&self) -> Result<(), BlockError> { Ok(()) }
}

fn mount(disk: &Arc<Disk>) -> Arc<Fs> {
    static NEXT: HostCounter = HostCounter::new(20_261_228_000);
    let id = NEXT.fetch_add(1, Ordering::Relaxed) as usize;
    let cache = Arc::new(BufferCache::with_capacity(YieldWait, 0));
    BreenFs::mount_writable(disk.clone(), cache, id, 1).unwrap()
}

/// The image each case starts from: directory `data` with files of several
/// extents, an empty directory, a symbolic link, an ACL, and `FILES` files.
fn base() -> Arc<Vec<u8>> {
    static BASE: OnceLock<Arc<Vec<u8>>> = OnceLock::new();
    BASE.get_or_init(|| {
        let disk = Disk::over(Arc::new(crate::test_image::image()));
        let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
        super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
        let fs = mount(&disk);
        let data = fs.create(ROOT_DIR, b"data", directory()).unwrap();
        for (name, pages) in [(b"old".as_slice(), 8), (b"victim", 3), (b"grown", 2), (b"sparse", 6)] {
            let node = made(&fs, data, name);
            for page in 0..pages {
                write(&fs, &node, page * PAGE, &[name[0]; BLOCK_SIZE]).unwrap();
            }
        }
        fs.create(data, b"empty", directory()).unwrap();
        for i in 0..FILES {
            made(&fs, data, format!("file-{i:04}").as_bytes());
            if i == FILES / 2 { fs.sync().unwrap(); }
        }
        let moved = made(&fs, data, b"moved");
        write(&fs, &moved, 0, b"moved").unwrap();
        fs.xattr(moved.ino, Xattr::Set { name: b"user.k", value: b"v", mode: XattrSet::Upsert }).unwrap();
        fs.sync().unwrap();
        fs.sync().unwrap();
        drop((moved, fs));
        Arc::new(disk.image())
    }).clone()
}

fn attrs(mode: u32) -> InodeAttrs { InodeAttrs::new(mode, 0, 0) }
fn directory() -> NewNode<'static> { NewNode::Directory { attrs: attrs(0o755) } }
fn regular() -> NewNode<'static> { NewNode::Regular { attrs: attrs(0o644) } }

/// open(2) with O_CREAT and O_EXCL.
fn open_new(fs: &Fs, dir: u64, name: &[u8]) -> Result<Arc<VNode>, Errno> {
    let mut node = None;
    fs.create_open(dir, name, NodeKind::Regular, &|_| Ok(attrs(0o644)),
        &mut |prepared| { node = Some(prepared); Ok(()) })?;
    Ok(node.expect("the created node"))
}
fn made(fs: &Fs, dir: u64, name: &[u8]) -> Arc<VNode> { open_new(fs, dir, name).unwrap() }

fn write(fs: &Fs, node: &VNode, offset: u64, bytes: &[u8]) -> Result<usize, Errno> {
    fs.write(node, WriteReq { at: WriteAt::Offset(offset), limit: u64::MAX, clear_setid: false }, bytes)
        .map(|written| written.bytes).map_err(|error| error.errno())
}
fn remove(fs: &Fs, dir: u64, name: &[u8], directory: bool) -> Result<(), Errno> {
    let expected = fs.lookup(dir, name)?;
    fs.remove(dir, name, Remove { directory, expected, owner: Kuid::ROOT, parent: fs.getattr(dir)?.attrs })
}
fn snapshot(name: &[u8]) -> SnapshotRequest {
    let mut request = SnapshotRequest { flags: 0, name_len: name.len() as u32, name: [0; 256] };
    request.name[..name.len()].copy_from_slice(name);
    request
}
fn acl() -> Vec<u8> {
    let mut bytes = posix_acl::VERSION.to_le_bytes().to_vec();
    let entries: [(u16, u16, u32); 5] = [(USER_OBJ, 6, u32::MAX), (USER, 4, 30), (GROUP_OBJ, 4, u32::MAX),
        (MASK, 6, u32::MAX), (OTHER, 0, u32::MAX)];
    for (tag, perm, id) in entries {
        bytes.extend_from_slice(&tag.to_le_bytes());
        bytes.extend_from_slice(&perm.to_le_bytes());
        bytes.extend_from_slice(&id.to_le_bytes());
    }
    bytes
}
fn commit(fs: &Fs) -> Result<bool, Errno> {
    let generation = fs.inner.state.lock().durable.generation + 1;
    fs.commit_generation_up_to(0, generation, true)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Edit {
    Create, OpenNew, Mkdir, Symlink, Unlink, UnlinkOpen, Rmdir, Rename, RenameOver, Exchange, Link,
    WriteNew, Overwrite, Append, WritePart, Shrink, ShrinkPart, Grow, Punch, Zero, Allocate, MappedWrite,
    Chmod, Utimes, Touch, SetFlags, SetXattr, RemoveXattr, SetAcl, ChmodAcl, Snapshot, EmptyRoot, DeleteSnapshot,
    Fsync, Commit,
}

/// What else is under way when the edit runs.
#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    /// Nothing: the first edit of a generation.
    Idle,
    /// The open generation holds changes of each kind the front end defers.
    Deferred,
    /// So does the generation a commit has just frozen, and the open one.
    Freezing,
    /// That commit has just ended, and the open generation's changes may still
    /// wait to be made on the one it installed.
    Landing,
}

/// The files an edit needs open or made before it, which is not swept.
struct Opened {
    data: u64,
    old: Arc<VNode>,
    grown: Arc<VNode>,
    moved: Arc<VNode>,
    held: Vec<Arc<VNode>>,
}

fn prepare(fs: &Fs, edit: Edit) -> Opened {
    let data = fs.lookup(ROOT_DIR, b"data").unwrap();
    let open = |name: &[u8]| fs.open(fs.lookup(data, name).unwrap()).unwrap();
    let files = Opened { data, old: open(b"old"), grown: open(b"grown"), moved: open(b"moved"), held: Vec::new() };
    // The front end takes no change while a volume has a snapshot, so only this edit has one.
    if edit == Edit::DeleteSnapshot { fs.snapshot_request(&snapshot(b"kept"), true).unwrap(); }
    if edit == Edit::ChmodAcl {
        fs.xattr_as(files.moved.ino, Xattr::Set { name: posix_acl::ACCESS_NAME, value: &acl(), mode: XattrSet::Upsert },
            Some(&Credentials::kernel())).unwrap();
    }
    files
}

/// Changes on names marked `tag` that no edit under test uses, and on `old`
/// and `grown`, which they do. The last ones are of each kind the front end
/// defers, and stay with it: the file tree lacks them when the edit begins.
fn defer(fs: &Fs, files: &mut Opened, tag: u8) {
    let name = |stem: &str| format!("{stem}-{}", tag as char).into_bytes();
    let data = files.data;
    let file = |n: usize| format!("file-{:04}", n + 20 * usize::from(tag - b'a')).into_bytes();
    if let [shrunk, gone, new, changed] = &files.held[..] {
        // Files that the generation before this one made and changed.
        write(fs, shrunk, 7 * PAGE, &[tag; 10]).unwrap();
        write(fs, gone, 100, &[tag; 100]).unwrap();
        write(fs, new, 3 * PAGE, &[tag; BLOCK_SIZE]).unwrap();
        write(fs, changed, 2 * PAGE, &[tag; BLOCK_SIZE]).unwrap();
        fs.setattr(changed.ino, SetAttr { uid: Some(Kuid::stored(9)), ..SetAttr::default() }).unwrap();
        fs.setattr(new.ino, SetAttr { uid: Some(Kuid::stored(9)), ..SetAttr::default() }).unwrap();
    } else {
        // These change the tree itself: a shrink that leaves extents past the
        // end, a growth over them, and the unlink of an open file.
        let shrunk = fs.open(fs.lookup(data, b"sparse").unwrap()).unwrap();
        fs.resize(&shrunk, PAGE + 5, false, &|_| Ok(())).unwrap();
        write(fs, &shrunk, 5 * PAGE, &[tag; BLOCK_SIZE]).unwrap();
        let gone = made(fs, data, &name("gone"));
        write(fs, &gone, 0, &[tag; 100]).unwrap();
        remove(fs, data, &name("gone"), false).unwrap();
        fs.create(data, &name("dir"), directory()).unwrap();
        fs.link(fs.lookup(data, &file(13)).unwrap(), data, &name("linked"), &|_, _| Ok(())).unwrap();
        files.held = vec![shrunk, gone];
    }
    let new = made(fs, data, &name("made"));
    write(fs, &new, 0, &[tag; 3 * BLOCK_SIZE]).unwrap();
    drop(made(fs, data, &name("away")));
    remove(fs, data, &name("away"), false).unwrap();
    remove(fs, data, &file(10), false).unwrap();
    remove(fs, data, &file(11), false).unwrap();
    fs.rename(data, &file(12), data, &name("renamed"), RenameMode::Replace, &|_, _, _, _| Ok(())).unwrap();
    fs.setattr(fs.lookup(data, &file(14)).unwrap(), SetAttr { mode: Some(0o600), ..SetAttr::default() }).unwrap();
    let changed = fs.open(fs.lookup(data, &file(15)).unwrap()).unwrap();
    fs.setattr(changed.ino, SetAttr { mode: Some(0o640), ..SetAttr::default() }).unwrap();
    write(fs, &changed, 0, &[tag; 2 * BLOCK_SIZE]).unwrap();
    write(fs, &files.old, 0, &[tag; BLOCK_SIZE]).unwrap();
    write(fs, &files.grown, 2 * PAGE, &[tag; BLOCK_SIZE]).unwrap();
    files.held.extend([new, changed]);
    let state = fs.inner.state.lock();
    let kinds = |list: &[Change]| list.iter().any(|change| matches!(change, Change::Inode { .. }))
        && list.iter().any(|change| matches!(change, Change::Vanished { .. }));
    assert!(state.roots.len() > 1 || kinds(&state.files.front_deferred), "the front end deferred too little");
}

fn run(fs: &Fs, files: &Opened, acl: &[u8], cred: &Credentials, edit: Edit, held: &mut Vec<Arc<VNode>>) -> Result<usize, Errno> {
    let data = files.data;
    let any = &|_: NodeAttrs| Ok(());
    let rename = |from: &[u8], to: &[u8], mode| fs.rename(data, from, data, to, mode, &|_, _, _, _| Ok(()));
    match edit {
        Edit::Create => fs.create(data, b"new", regular()).map(|_| 0),
        Edit::OpenNew => open_new(fs, data, b"new").map(|node| { held.push(node); 0 }),
        Edit::Mkdir => fs.create(data, b"new", directory()).map(|_| 0),
        Edit::Symlink => fs.create(data, b"new", NewNode::Symlink { attrs: attrs(0o777), target: b"old" }).map(|_| 0),
        Edit::Unlink => remove(fs, data, b"victim", false).map(|_| 0),
        Edit::UnlinkOpen => remove(fs, data, b"old", false).map(|_| 0),
        Edit::Rmdir => remove(fs, data, b"empty", true).map(|_| 0),
        Edit::Rename => rename(b"moved", b"new", RenameMode::Replace).map(|_| 0),
        Edit::RenameOver => rename(b"moved", b"victim", RenameMode::Replace).map(|_| 0),
        Edit::Exchange => rename(b"moved", b"victim", RenameMode::Exchange).map(|_| 0),
        Edit::Link => fs.link(files.old.ino, data, b"new", &|_, _| Ok(())).map(|_| 0),
        Edit::WriteNew => write(fs, &files.moved, 0, &[b'w'; 4 * BLOCK_SIZE]),
        Edit::Overwrite => write(fs, &files.old, PAGE, &[b'w'; BLOCK_SIZE]),
        Edit::Append => write(fs, &files.old, 8 * PAGE, &[b'w'; BLOCK_SIZE]),
        Edit::WritePart => write(fs, &files.old, 3 * PAGE + 7, b"part"),
        Edit::Shrink => fs.resize(&files.old, 2 * PAGE, false, any).map(|_| 0),
        Edit::ShrinkPart => fs.resize(&files.old, 2 * PAGE + 9, false, any).map(|_| 0),
        Edit::Grow => fs.resize(&files.old, 20 * PAGE + 9, false, any).map(|_| 0),
        Edit::Punch => fs.fallocate(&files.old, 3, 2 * PAGE, 2 * PAGE, false).map(|_| 0),
        Edit::Zero => fs.fallocate(&files.old, 0x10, 2 * PAGE + 3, 100, false).map(|_| 0),
        Edit::Allocate => fs.fallocate(&files.old, 0, 9 * PAGE, PAGE, false).map(|_| 0),
        Edit::MappedWrite => {
            let io = fs.mapping_io(&files.old)?;
            fs.writeback_pages(&files.old, 1, &[b'm'; BLOCK_SIZE], io.as_ref()).map(|_| 0)
        }
        Edit::Chmod | Edit::ChmodAcl => fs.setattr(files.moved.ino,
            SetAttr { mode: Some(0o600), uid: Some(Kuid::stored(7)), ..SetAttr::default() }).map(|_| 0),
        Edit::Utimes => fs.setattr(files.moved.ino,
            SetAttr { mtime: Some(Timestamp { sec: 1_000, nsec: 0 }), ..SetAttr::default() }).map(|_| 0),
        Edit::Touch => {
            files.moved.pin::<NodePin<YieldWait>>().unwrap().touched
                .record(fs.inner.generation.load(Ordering::Acquire), true, 90_000_000_000_001);
            fs.getattr(files.moved.ino).map(|_| 0)
        }
        Edit::SetFlags => fs.set_inode_flags(files.moved.ino, 0, crate::fs::attrs::inode_flags::APPEND).map(|_| 0),
        Edit::SetXattr => fs.xattr(files.old.ino,
            Xattr::Set { name: b"user.n", value: &[b'x'; 900], mode: XattrSet::Upsert }).map(|_| 0),
        Edit::RemoveXattr => fs.xattr(files.moved.ino, Xattr::Remove { name: b"user.k" }).map(|_| 0),
        Edit::SetAcl => fs.xattr_as(files.moved.ino,
            Xattr::Set { name: posix_acl::ACCESS_NAME, value: acl, mode: XattrSet::Upsert },
            Some(cred)).map(|_| 0),
        Edit::Snapshot => fs.snapshot_request(&snapshot(b"new"), true).map(|_| 0),
        Edit::EmptyRoot => {
            fs.snapshot_request(&SnapshotRequest { flags: SNAPSHOT_EMPTY, ..snapshot(b"new") }, true).map(|_| 0)
        }
        Edit::DeleteSnapshot => fs.snapshot_request(&snapshot(b"kept"), false).map(|_| 0),
        Edit::Fsync => fs.fsync(&files.old, false).map(|_| 0),
        Edit::Commit => commit(fs).map(|_| 0),
    }
}

/// What a program can see of the files the edits use: each name with its
/// attributes, its bytes as runs, and its extended attributes, and the names
/// of the snapshots.
fn view(fs: &Fs, data: u64) -> Vec<String> {
    let mut lines = Vec::new();
    for name in [b"old".as_slice(), b"victim", b"grown", b"sparse", b"empty", b"moved", b"new", b"made-a", b"made-b",
        b"gone-a", b"renamed-a", b"linked-a", b"file-0010", b"file-0014", b"file-0015"]
    {
        let shown = String::from_utf8_lossy(name);
        let ino = match fs.lookup(data, name) {
            Ok(ino) => ino,
            Err(error) => { lines.push(format!("{shown}: {error:?}")); continue; }
        };
        let at = fs.getattr(ino).unwrap();
        let mut line = format!("{shown}: {:?} mode={:o} uid={:?} nlink={} size={} mtime={}", at.kind, at.attrs.mode,
            at.attrs.uid, at.nlink, at.size, if at.times.mtime.sec == 1_000 { 1_000 } else { 0 });
        if at.kind == NodeKind::Regular {
            let node = fs.open(ino).unwrap();
            let mut bytes = vec![0xee; at.size as usize];
            assert_eq!(fs.read(&node, 0, &mut bytes), Ok(bytes.len()));
            for run in bytes.chunk_by(|a, b| a == b) { line += &format!(" {}x{:02x}", run.len(), run[0]); }
        }
        let mut names = [0; 256];
        let len = fs.xattr(ino, Xattr::List { names: &mut names }).unwrap();
        line += &format!(" {}", String::from_utf8_lossy(&names[..len]));
        lines.push(line);
    }
    let mut cursor = 0;
    loop {
        let next = fs.snapshot_next(cursor).unwrap();
        if next.id == 0 { break; }
        lines.push(format!("snapshot {}", String::from_utf8_lossy(&next.root.name[..next.root.name_len as usize])));
        cursor = next.id;
    }
    lines
}

/// Commit the open generation, and run `during` once just after the freeze, at
/// the first point where the mount's lock is free. None if there was none.
fn with_commit<T: 'static>(fs: &Fs, during: impl FnOnce() -> T + 'static) -> (Result<bool, Errno>, Option<T>) {
    let lock_id = &fs.inner.state as *const _ as usize;
    let result = unswept(|| Rc::new(RefCell::new(None)));
    let (output, mut during, mut armed, mut held) = (result.clone(), Some(during), false, false);
    unswept(|| context::observer(Some(Box::new(move |event| match event {
        Event::Acquire(id) if id == lock_id => held = true,
        Event::Release(id) if id == lock_id => held = false,
        Event::Phase { op: "commit", phase: "publication", begin: true } => armed = true,
        Event::Point if armed && !held => {
            if let Some(run) = during.take() { *output.borrow_mut() = Some(run()); }
        }
        _ => (),
    }))));
    let committed = commit(fs);
    context::observer(None);
    let value = result.borrow_mut().take();
    (committed, value)
}

struct Case {
    /// The memory requests the edit made.
    points: usize,
    result: Result<usize, Errno>,
    /// What latched the mount.
    latched: Option<(&'static str, i32)>,
    /// What programs see after the edit.
    after: Vec<String>,
    /// The first check that failed.
    wrong: Option<String>,
}

/// The edit under test, with the memory requests `refused` names (the first,
/// and how many; a first of 0 refuses none): what it answered, and how many
/// requests it made. With None it does not run. Nothing here reads the volume
/// first, because a read can settle what the front end defers.
fn swept(fs: &Fs, files: &Opened, edit: Edit, refused: Option<(usize, usize)>)
    -> (Result<usize, Errno>, usize, Vec<Arc<VNode>>)
{
    let (mut held, acl, cred) = (Vec::with_capacity(4), acl(), Credentials::kernel());
    let Some((first, length)) = refused else { return (Ok(0), 0, held) };
    let (result, points) = sweep_window(first, length, || run(fs, files, &acl, &cred, edit, &mut held));
    (result, points, held)
}

fn case(edit: Edit, state: State, refused: Option<(usize, usize)>, seen: &mut Vec<u64>) -> Case {
    let _cold = test_ram(0);
    let disk = Disk::over(base());
    let fs = mount(&disk);
    let base_incompat = fs.inner.state.lock().durable.incompat;
    let files = Rc::new(RefCell::new(prepare(&fs, edit)));
    if state != State::Idle { defer(&fs, &mut files.borrow_mut(), b'a'); }
    let (data, moved) = (files.borrow().data, files.borrow().moved.ino);
    // The changes made during a commit.
    let beside = {
        let (live, files) = (fs.clone(), files.clone());
        move || defer(&live, &mut files.borrow_mut(), b'b')
    };
    let (result, points, held) = match state {
        State::Idle | State::Deferred => {
            drop(beside);
            swept(&fs, &files.borrow(), edit, refused)
        }
        // The commit itself is swept, and the changes made during it are not.
        State::Freezing if edit == Edit::Commit => {
            let (first, length) = refused.unwrap_or((0, 0));
            let ((committed, ran), points) = sweep_window(first, length,
                || with_commit(&fs, move || unswept(beside)));
            // A commit refused before its freeze ran nothing beside it.
            if ran.is_none() { defer(&fs, &mut files.borrow_mut(), b'b'); }
            (committed.map(|_| 0), points, Vec::new())
        }
        State::Freezing => {
            let (live, files) = (fs.clone(), files.clone());
            with_commit(&fs, move || {
                beside();
                swept(&live, &files.borrow(), edit, refused)
            }).1.expect("the commit reached no free point after its freeze")
        }
        State::Landing => {
            with_commit(&fs, beside).1.expect("the commit reached no free point after its freeze");
            swept(&fs, &files.borrow(), edit, refused)
        }
    };
    let latched = fs.failure();
    let wrong = RefCell::new(None);
    let check = |ok: bool, what: &dyn Fn() -> String| if !ok { wrong.borrow_mut().get_or_insert_with(what); };
    check(latched.is_none(), &|| format!("latched {latched:?}"));
    check(matches!(result, Ok(_) | Err(Errno(ENOMEM))), &|| format!("answered {result:?}"));
    let mut after = Vec::new();
    if latched.is_none() {
        check(!fs.inner.state.lock().files.poisoned(), &|| "poisoned".into());
        after = view(&fs, data);
        // The volume takes the next edit of each sort, and commits.
        let next = open_new(&fs, data, b"next").and_then(|node| write(&fs, &node, 0, b"next"));
        check(next == Ok(4), &|| format!("the next create and write: {next:?}"));
        let next = remove(&fs, data, b"file-0100", false);
        check(next == Ok(()), &|| format!("the next unlink: {next:?}"));
        drop((held, files));
        let next = fs.sync().and_then(|()| fs.sync());
        check(next == Ok(()), &|| format!("the next commit: {next:?}, {:?}", fs.failure()));
        let kept = view(&fs, data);
        check(kept == after, &|| format!("the commit changed {}", difference(&after, &kept)));
        // Only a stored inode with flags or an ACL makes the volume one that older kernels refuse.
        // An edit that did not happen must not.
        let (incompat, needed) = {
            let mut state = fs.inner.state.lock();
            (state.durable.incompat, state.inode(moved).unwrap().incompat())
        };
        check(incompat == base_incompat | needed,
            &|| format!("incompat went from {base_incompat:#x} to {incompat:#x}, and the inode needs {needed:#x}"));
        drop(fs);
        if wrong.borrow().is_none() && fresh(&disk, seen) {
            crate::test_image::check(&disk.image(), "full-memory");
            let again = mount(&disk);
            let kept = view(&again, data);
            check(kept == after, &|| format!("the disk differs in {}", difference(&after, &kept)));
        }
    }
    Case { points, result, latched, after, wrong: wrong.into_inner() }
}

/// Whether no case of this sweep left this disk before.
fn fresh(disk: &Disk, seen: &mut Vec<u64>) -> bool {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    disk.written.lock().unwrap().hash(&mut hash);
    let hash = hash.finish();
    let fresh = !seen.contains(&hash);
    if fresh { seen.push(hash); }
    fresh
}

fn difference(a: &[String], b: &[String]) -> String {
    a.iter().zip(b).find(|(a, b)| a != b).map_or_else(|| "the number of lines".into(), |(a, b)| format!("{a:?} and {b:?}"))
}

/// Refuse the memory requests of `edit` in turn (`STRIDE`), alone and with those after
/// it, in each state it can run in. Prints a line per state, and fails if one
/// refusal latched the mount or left the edit in part.
fn sweep(edit: Edit) {
    let mut faults = Vec::new();
    let stride = if std::env::var_os("BREENFS_FULL_MEMORY_EACH").is_some() { 1 } else { STRIDE };
    for state in [State::Idle, State::Deferred, State::Freezing, State::Landing] {
        // These wait for the commit under way, which this same thread makes.
        if state == State::Freezing && matches!(edit,
            Edit::Fsync | Edit::Snapshot | Edit::EmptyRoot | Edit::DeleteSnapshot | Edit::Punch) { continue; }
        let mut seen = Vec::new();
        let before = case(edit, state, None, &mut seen);
        assert_eq!(before.wrong, None, "{state:?} before {edit:?}");
        let whole = case(edit, state, Some((0, 0)), &mut seen);
        assert_eq!(whole.wrong, None, "{edit:?} {state:?} with no refusal");
        assert!(whole.points > 0 && whole.result.is_ok(), "{edit:?} {state:?}: {:?}", whole.result);
        for (length, kind) in [(1, "one"), (LASTING, "lasting")] {
            let (mut latched, mut partial, mut example) = (0, 0, None);
            for first in (1 + (edit as usize + state as usize + length) % stride..=whole.points).step_by(stride) {
                let case = case(edit, state, Some((first, length)), &mut seen);
                let wrong = case.wrong.or_else(|| {
                    // A write may end early, as write(2) lets it.
                    let short = matches!((case.result, whole.result), (Ok(done), Ok(all)) if done < all);
                    let expected = if case.result.is_ok() || edit == Edit::Commit { &whole.after } else { &before.after };
                    (!short && case.after != *expected).then(|| {
                        format!("answered {:?}, but: {}", case.result, difference(expected, &case.after))
                    })
                });
                if case.latched.is_some() { latched += 1; } else if wrong.is_some() { partial += 1; }
                if example.is_none() { example = wrong.map(|wrong| format!("request {first}: {wrong}")); }
            }
            println!("full-memory {edit:?} {state:?} refused={kind} requests={} latched={latched} partial={partial} {}",
                whole.points, example.as_deref().unwrap_or(""));
            faults.extend(example.map(|example| format!("{edit:?} {state:?} {kind}: {example}")));
        }
    }
    assert!(faults.is_empty(), "{faults:#?}");
}

macro_rules! sweeps {
    ($($name:ident: $edit:ident,)*) => { $(#[test] fn $name() { sweep(Edit::$edit); })* };
}
sweeps! {
    create: Create, open_new_file: OpenNew, mkdir: Mkdir, symlink: Symlink, unlink: Unlink,
    unlink_open_file: UnlinkOpen, rmdir: Rmdir, rename: Rename, rename_over: RenameOver, exchange: Exchange,
    link: Link, write_new: WriteNew, overwrite: Overwrite, append: Append, write_part: WritePart, shrink: Shrink,
    shrink_part: ShrinkPart, grow: Grow, punch: Punch, zero: Zero, allocate: Allocate, mapped_write: MappedWrite,
    chmod: Chmod, utimes: Utimes, touch: Touch, set_xattr: SetXattr, remove_xattr: RemoveXattr, set_acl: SetAcl,
    chmod_acl: ChmodAcl, set_flags: SetFlags, snapshot_create: Snapshot, empty_root: EmptyRoot, snapshot_delete: DeleteSnapshot, fsync: Fsync, publish: Commit,
}
