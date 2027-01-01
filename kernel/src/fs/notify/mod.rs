//! The watches of inotify(7), and what tells them of a change. `syscall::inotify`
//! has the calls.
//!
//! What a call on a file costs while nobody watches for its event is one test of a
//! flag (`wanted`); all else here is cold. A watch goes by the inode's filesystem
//! and number, by the number alone for a file of shared memory, or by the pathname
//! for what a virtual filesystem generates, and keeps neither the file nor its
//! mount: the file's end and the last unmount end it.
pub mod rules;

use crate::fs::namei::{FinalPart, Resolved, Target};
use crate::fs::vfs::{gone, held_names::HeldName, mount, names, NodeKind, VNode};
use crate::ipc::fd::{FdKind, FileDescriptor};
use crate::ipc::shmem::{self, ShmFile, ShmObject};
use crate::sync::SpinLock;
use crate::syscall::{errno::{EEXIST, EINVAL, EMFILE, ENOMEM, ENOSPC}, SyscallResult};
use crate::task::waitqueue::WaitQueue;
use crate::fs::attrs::Kuid;
use alloc::{sync::Arc, vec::Vec};
use core::any::Any;
use core::sync::atomic::{AtomicU32, Ordering};
use rules::*;

/// /proc/sys/fs/inotify, with the limits that Linux starts with.
pub struct Limits {
    pub queued_events: AtomicU32,
    pub user_instances: AtomicU32,
    pub user_watches: AtomicU32,
}

pub static LIMITS: Limits = Limits {
    queued_events: AtomicU32::new(16384),
    user_instances: AtomicU32::new(128),
    user_watches: AtomicU32::new(65536),
};

/// The events that some watch asks for, with `HELD` while there is a watch.
static WANTED: AtomicU32 = AtomicU32::new(0);
/// A bit that is no event's.
pub const HELD: u32 = 1 << 20;
/// Any event at all.
pub const ANY: u32 = EVENTS | HELD;

/// Whether a watch asks for one of `events`: the one test that a file nobody
/// watches costs.
#[inline(always)]
pub fn wanted(events: u32) -> bool {
    WANTED.load(Ordering::Relaxed) & events != 0
}

/// What a watch goes by.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Key {
    space: u64,
    ino: u64,
}

const SHARED: u64 = 1 << 61;
const USER: u64 = 1 << 62;
const VIRTUAL: u64 = 1 << 63;

impl Key {
    /// An inode of the filesystem whose VNodes have this `mount`.
    pub fn inode(mount: usize, ino: u64) -> Self {
        Self { space: mount as u64, ino }
    }

    fn node(node: &VNode) -> Self {
        Self::inode(node.mount, node.ino)
    }

    /// A file of a filesystem that a program serves.
    pub fn user(mount: u64, node: u64) -> Self {
        Self { space: USER | mount, ino: node }
    }

    /// A file of shared memory, whatever name of /dev/shm it has, if it has one.
    fn shared(object: &ShmObject) -> Self {
        Self { space: SHARED, ino: object.ino() }
    }

    /// The folder of the files of shared memory that have a name.
    fn shared_folder() -> Self {
        Self::path(b"/dev/shm")
    }

    /// A generated file, by its pathname (FNV-1a).
    fn path(path: &[u8]) -> Self {
        let ino = path.iter().fold(0xcbf2_9ce4_8422_2325, |hash: u64, &byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        });
        Self { space: VIRTUAL, ino }
    }

    fn bucket(self) -> &'static SpinLock<Vec<Entry>> {
        &WATCHES[(self.ino ^ self.ino >> 32 ^ self.space) as usize % WATCHES.len()]
    }
}

pub struct Watch {
    pub wd: i32,
    key: Key,
    mask: AtomicU32,
    directory: bool,
    /// st_dev and st_ino, for /proc/PID/fdinfo.
    pub device: u64,
    pub ino: u64,
}

impl Watch {
    pub fn mask(&self) -> u32 {
        self.mask.load(Ordering::Relaxed)
    }
}

struct Entry {
    watch: Arc<Watch>,
    owner: Arc<Instance>,
}

static WATCHES: [SpinLock<Vec<Entry>>; 256] = [const { SpinLock::new(Vec::new()) }; 256];

/// The instances and watches of each user, and the watches of all.
struct Counts {
    users: Vec<(Kuid, u32, u32)>,
    watches: u32,
}

static COUNTS: SpinLock<Counts> = SpinLock::new(Counts { users: Vec::new(), watches: 0 });

impl Counts {
    fn user(&mut self, uid: Kuid) -> Result<&mut (Kuid, u32, u32), i32> {
        let at = match self.users.iter().position(|user| user.0 == uid) {
            Some(at) => at,
            None => {
                self.users.try_reserve(1).map_err(|_| ENOMEM)?;
                self.users.push((uid, 0, 0));
                self.users.len() - 1
            }
        };
        Ok(&mut self.users[at])
    }

    /// A watch of `uid` that asks for `mask`.
    fn add_watch(uid: Kuid, mask: u32) -> Result<(), i32> {
        let mut counts = COUNTS.lock();
        let user = counts.user(uid)?;
        if user.2 >= LIMITS.user_watches.load(Ordering::Relaxed) {
            return Err(ENOSPC);
        }
        user.2 += 1;
        counts.watches += 1;
        WANTED.fetch_or(mask & EVENTS | HELD, Ordering::SeqCst);
        Ok(())
    }

    fn drop_watch(uid: Kuid) {
        let mut counts = COUNTS.lock();
        if let Ok(user) = counts.user(uid) {
            user.2 -= 1;
        }
        counts.watches -= 1;
        if counts.watches == 0 {
            WANTED.store(0, Ordering::SeqCst);
        }
    }
}

struct Inside {
    queue: Queue,
    /// In the order they were made.
    watches: Vec<Arc<Watch>>,
    /// The latest watch descriptor. "Watch descriptors ... are allocated ... from 1",
    /// and no number is used again.
    last: i32,
}

/// An inotify instance: what a descriptor of inotify_init1(2) and its watches share.
pub struct Instance {
    inside: SpinLock<Inside>,
    pub waits: Arc<WaitQueue>,
    uid: Kuid,
}

impl Instance {
    pub fn new(uid: Kuid) -> Result<Arc<Self>, i32> {
        let limit = LIMITS.queued_events.load(Ordering::Relaxed) as usize;
        let inside = Inside { queue: Queue::new(limit), watches: Vec::new(), last: 0 };
        let waits = Arc::try_new(WaitQueue::new()).map_err(|_| ENOMEM)?;
        let instance = Arc::try_new(Self { inside: SpinLock::new(inside), waits, uid }).map_err(|_| ENOMEM)?;
        let mut counts = COUNTS.lock();
        let user = counts.user(uid)?;
        if user.1 >= LIMITS.user_instances.load(Ordering::Relaxed) {
            return Err(EMFILE);
        }
        user.1 += 1;
        Ok(instance)
    }

    /// The last descriptor closed: all its watches end, and nobody is told.
    pub fn close(&self) {
        while let Some(watch) = { let mut inside = self.inside.lock(); inside.watches.pop() } {
            forget(self, &watch);
        }
        if let Ok(user) = COUNTS.lock().user(self.uid) {
            user.1 -= 1;
        }
    }

    pub fn with_queue<T>(&self, look: impl FnOnce(&mut Queue) -> T) -> T {
        look(&mut self.inside.lock().queue)
    }

    /// Its `n`th watch, the newest first, for /proc/PID/fdinfo.
    pub fn watch(&self, n: usize) -> Option<Arc<Watch>> {
        self.inside.lock().watches.iter().rev().nth(n).cloned()
    }

    fn wake(&self) {
        if crate::process::process_manager_held_on_current_cpu() {
            self.waits.notify_all_deferred();
        } else {
            self.waits.notify_all();
        }
    }

    /// inotify_add_watch(2): the watch on `subject` there is, with `mask`, or a new one.
    pub fn add(self: &Arc<Self>, subject: &Subject, mask: u32) -> Result<i32, i32> {
        let key = subject.place.own;
        let mut inside = self.inside.lock();
        if let Some(watch) = inside.watches.iter().find(|watch| watch.key == key) {
            if mask & IN_MASK_CREATE != 0 {
                return Err(EEXIST);
            }
            let before = if mask & IN_MASK_ADD != 0 { watch.mask() } else { 0 };
            watch.mask.store(before | mask & KEPT, Ordering::Relaxed);
            WANTED.fetch_or(mask & EVENTS, Ordering::SeqCst);
            return Ok(watch.wd);
        }
        inside.watches.try_reserve(1).map_err(|_| ENOMEM)?;
        let Subject { ref place, device, ino } = *subject;
        let wd = inside.last + 1;
        let watch = Watch { wd, key, mask: AtomicU32::new(mask & KEPT), directory: place.directory, device, ino };
        let watch = Arc::try_new(watch).map_err(|_| ENOMEM)?;
        {
            let mut entries = key.bucket().lock();
            entries.try_reserve(1).map_err(|_| ENOMEM)?;
            Counts::add_watch(self.uid, mask)?;
            entries.push(Entry { watch: watch.clone(), owner: self.clone() });
        }
        inside.watches.push(watch);
        inside.last = wd;
        Ok(wd)
    }

    /// inotify_rm_watch(2), with the IN_IGNORED that tells of it.
    pub fn remove(&self, wd: i32) -> Result<(), i32> {
        let watch = {
            let inside = self.inside.lock();
            inside.watches.iter().find(|watch| watch.wd == wd).cloned().ok_or(EINVAL)
        }?;
        self.end(&watch, None);
        Ok(())
    }

    /// End `watch`, telling of `last` and that it ended.
    fn end(&self, watch: &Arc<Watch>, last: Option<Event>) {
        {
            let mut inside = self.inside.lock();
            let Some(at) = inside.watches.iter().position(|other| other.wd == watch.wd) else { return };
            inside.watches.remove(at);
            if let Some(last) = last {
                inside.queue.push(last);
            }
            inside.queue.push(Event::plain(watch.wd, IN_IGNORED));
        }
        forget(self, watch);
        self.wake();
    }

    fn tell(&self, watch: &Arc<Watch>, event: Event) {
        if watch.mask() & IN_ONESHOT != 0 {
            return self.end(watch, Some(event));
        }
        let news = {
            let mut inside = self.inside.lock();
            // Nothing follows a watch's IN_IGNORED.
            inside.watches.iter().any(|other| other.wd == watch.wd) && inside.queue.push(event)
        };
        if news {
            self.wake();
        }
    }
}

/// Take `watch` out of the registry.
fn forget(owner: &Instance, watch: &Arc<Watch>) {
    let entry = {
        let mut entries = watch.key.bucket().lock();
        entries.iter().position(|entry| Arc::ptr_eq(&entry.watch, watch)).map(|at| entries.remove(at))
    };
    if entry.is_some() {
        Counts::drop_watch(owner.uid);
    }
}

/// What a watch is put on.
pub struct Subject {
    pub place: Place,
    pub device: u64,
    pub ino: u64,
}

/// The entries of `key` that `wants` takes, one at a time and with no lock held. A
/// watch that is made or ended meanwhile may or may not be among them.
fn each(key: Key, wants: impl Fn(&Watch) -> bool, mut found: impl FnMut(&Arc<Instance>, &Arc<Watch>)) {
    let mut seen: Option<usize> = None;
    loop {
        // By address, which orders them however the list moves.
        let next = {
            let entries = key.bucket().lock();
            entries
                .iter()
                .filter(|entry| entry.watch.key == key && wants(&entry.watch))
                .map(|entry| (Arc::as_ptr(&entry.watch) as usize, entry))
                .filter(|(at, _)| seen.is_none_or(|seen| *at < seen))
                .max_by_key(|(at, _)| *at)
                .map(|(at, entry)| (at, entry.watch.clone(), entry.owner.clone()))
        };
        let Some((at, watch, owner)) = next else { return };
        seen = Some(at);
        found(&owner, &watch);
    }
}

pub fn watched(key: Key) -> bool {
    key.bucket().lock().iter().any(|entry| entry.watch.key == key)
}

/// Tell the watches on `key` of `event`, which has `name` when it is about an entry
/// of the directory they watch. `unlinked`: the entry has gone.
fn deliver(key: Key, event: u32, cookie: u32, name: &[u8], unlinked: bool) {
    let wants = |watch: &Watch| {
        let mask = watch.mask();
        event & mask & EVENTS != 0 && !(unlinked && mask & IN_EXCL_UNLINK != 0)
    };
    each(key, wants, |owner, watch| {
        let mut text = Vec::new();
        if text.try_reserve_exact(name.len()).is_ok() {
            text.extend_from_slice(name);
        }
        owner.tell(watch, Event { wd: watch.wd, mask: event, cookie, name: text });
    });
}

const fn isdir(directory: bool) -> u32 {
    if directory { IN_ISDIR } else { 0 }
}

/// Where an open or named file is: what tells the watches of its directory and its own.
pub struct Place {
    own: Key,
    above: Option<(Key, Vec<u8>)>,
    directory: bool,
    /// The file itself, so that it is still the one that was found, and ends after its
    /// close was told, and after a watch was put on it, which its end then ends.
    kept: Option<Arc<dyn Any + Send + Sync>>,
}

impl Place {
    fn own(key: Key, directory: bool) -> Self {
        Self { own: key, above: None, directory, kept: None }
    }

    fn below(mut self, above: Option<Key>, name: &[u8]) -> Self {
        let mut text = Vec::new();
        if let Some(above) = above.filter(|_| !name.is_empty() && text.try_reserve_exact(name.len()).is_ok()) {
            text.extend_from_slice(name);
            self.above = Some((above, text));
        }
        self
    }

    /// A generated file's.
    pub fn generated(path: &[u8], directory: bool) -> Self {
        let path = match path { [rest @ .., b'/'] if !rest.is_empty() => rest, _ => path };
        let cut = path.iter().rposition(|&byte| byte == b'/').unwrap_or(0);
        let above = (cut != 0).then(|| Key::path(&path[..cut]));
        Self::own(Key::path(path), directory).below(above, path.get(cut + 1..).unwrap_or(&[]))
    }

    /// A file of shared memory's, which has `name` in /dev/shm unless that is empty.
    fn shared(object: &Arc<ShmObject>, name: &[u8]) -> Self {
        let mut place = Self::own(Key::shared(object), false).below(Some(Key::shared_folder()), name);
        place.kept = Some(object.clone());
        place
    }

    pub fn is_directory(&self) -> bool {
        self.directory
    }

    pub fn keep(&mut self, node: Arc<VNode>) {
        self.kept = Some(node);
    }

    /// The file of shared memory that it is of.
    pub fn shared_memory(&self) -> Option<&ShmObject> {
        self.kept.as_ref()?.downcast_ref()
    }

    /// A new file's.
    pub fn made(own: Key, above: Option<Key>, name: &[u8]) -> Self {
        Self::own(own, false).below(above, name)
    }

    pub fn tell(&self, event: u32) {
        let event = event | isdir(self.directory);
        if let Some((above, name)) = &self.above {
            deliver(*above, event, 0, name, false);
        }
        deliver(self.own, event, 0, &[], false);
    }

    /// An event of the file alone, not told to its directory.
    pub fn tell_own(&self, event: u32) {
        deliver(self.own, event | isdir(self.directory), 0, &[], false);
    }

    /// An event of its name, told to its directory alone.
    pub fn tell_name(&self, event: u32) {
        if let Some((above, name)) = &self.above {
            deliver(*above, event | isdir(self.directory), 0, name, false);
        }
    }
}

/// Where a pathname led: None when it named nothing.
pub fn place(resolved: &Resolved<Vec<u8>>) -> Option<Place> {
    let name = resolved.final_name();
    match resolved.target {
        _ if resolved.held.is_some() => resolved.held.as_ref().and_then(held),
        Target::Inode { mount, ino, file_type } => {
            let device = resolved.device()?;
            let place = Place::own(Key::inode(device, ino), file_type == NodeKind::Directory);
            if resolved.final_part == FinalPart::Name || mount::root_inode(mount.0) == Some(ino) {
                return Some(place.below((resolved.parent != 0).then(|| Key::inode(device, resolved.parent)), name));
            }
            // The walk stands in the directory, and looked up no name of it.
            let found = mount::filesystem(mount.0).and_then(|fs| names::parent_name(&*fs.open(ino)?));
            Some(match found {
                Ok((parent, name)) => place.below(Some(Key::node(&parent)), &name),
                Err(_) => place,
            })
        }
        Target::User { node: 0, .. } | Target::Absent { .. } => None,
        Target::User { mount, node, parent } => {
            let above = parent.map(|parent| Key::user(mount, parent));
            let directory = resolved.final_part != FinalPart::Name
                || crate::fs::ufs::path::getattr(mount, node).is_ok_and(|attr| crate::fs::ufs::path::attrs(attr).is_dir());
            Some(Place::own(Key::user(mount, node), directory).below(above, name))
        }
        Target::Virtual => {
            let path = resolved.virtual_path()?;
            if let Some(object) = shmem::named(path) {
                return object.map(|object| Place::shared(&object, name));
            }
            let (_, _, kind) = crate::syscall::fs::generated_identity(path)?;
            Some(Place::generated(path.as_bytes(), kind))
        }
    }
}

/// Tell of `event` on the file that a pathname led to.
#[cold]
pub fn resolved(resolved: &Resolved<Vec<u8>>, event: u32) {
    if let Some(place) = place(resolved) {
        place.tell(event);
    }
}

/// Tell the watches on directory `parent` of an entry's `event`.
#[cold]
pub fn entry(mount: usize, parent: u64, name: &[u8], directory: bool, event: u32) {
    deliver(Key::inode(mount, parent), event | isdir(directory), 0, name, false);
}

/// `entry`, on a filesystem that a program serves.
#[cold]
pub fn user_entry(mount: u64, parent: u64, name: &[u8], directory: bool, event: u32) {
    deliver(Key::user(mount, parent), event | isdir(directory), 0, name, false);
}

/// One side of a rename(2): the filesystem, the directory, and the name.
pub struct Side<'a>(pub Key, pub &'a [u8]);

/// `moved` went from one name to the other, and took the place of what `over` tells of.
#[cold]
pub fn renamed(from: &Side<'_>, to: &Side<'_>, moved: Key, directory: bool, over: impl FnOnce()) {
    static COOKIE: AtomicU32 = AtomicU32::new(0);
    // No other event has a cookie, and theirs is 0.
    let cookie = loop {
        let cookie = COOKIE.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        if cookie != 0 { break cookie; }
    };
    deliver(from.0, IN_MOVED_FROM | isdir(directory), cookie, from.1, false);
    deliver(to.0, IN_MOVED_TO | isdir(directory), cookie, to.1, false);
    over();
    deliver(moved, IN_MOVE_SELF, 0, &[], false);
}

/// The file at the end of a call that may take one of its names, held when it is
/// watched, so that what becomes of it can be told.
pub struct Victim(Arc<VNode>);

impl Victim {
    #[cold]
    pub fn hold(directory: &VNode, ino: u64) -> Option<Self> {
        if !watched(Key::inode(directory.mount, ino)) {
            return None;
        }
        directory.filesystem.open(ino).ok().map(Self)
    }

    /// Its name has gone: its count of links is another, and with its last name and
    /// its last open its watches end. What a directory loses is only its end.
    pub fn lost_name(&self, directory: bool) {
        let node = &self.0;
        if !directory {
            deliver(Key::node(node), IN_ATTRIB, 0, &[], false);
        }
        if directory || node.filesystem.getattr(node.ino).map_or(true, |attrs| attrs.nlink == 0) {
            nameless(node);
        }
    }
}

/// `node`'s file has no name: a watch on it ends with its last open.
pub fn nameless(node: &VNode) {
    gone::mark(node, ended);
}

/// The last VNode of a file without a name went.
fn ended(mount: usize, ino: u64) {
    end_all(Key::inode(mount, ino));
}

/// The end of a file: IN_DELETE_SELF for each watch that asks for it, and IN_IGNORED.
fn end_all(key: Key) {
    each(key, |_| true, |owner, watch| {
        let asked = watch.mask() & IN_DELETE_SELF != 0;
        owner.end(watch, asked.then(|| Event::plain(watch.wd, IN_DELETE_SELF)));
    });
}

/// A file that a program serves, or a generated one, lost its name. Who has it open is
/// not known here, so its watches end now.
#[cold]
pub fn user_gone(mount: u64, node: u64) {
    end_all(Key::user(mount, node));
}

/// `user_gone` for a generated file, which had one name.
#[cold]
pub fn generated_gone(path: &str) {
    let place = Place::generated(path.as_bytes(), false);
    place.tell_own(IN_ATTRIB);
    end_all(place.own);
    place.tell_name(IN_DELETE);
}

/// The file of shared memory has gone, with its last name, descriptor, and mapping.
#[cold]
pub fn shared_ended(object: &ShmObject) {
    end_all(Key::shared(object));
}

/// link(2): the file of shared memory got `name` in /dev/shm.
#[cold]
pub fn shared_linked(object: &ShmObject, name: &str) {
    deliver(Key::shared(object), IN_ATTRIB, 0, &[], false);
    deliver(Key::shared_folder(), IN_CREATE, 0, name.as_bytes(), false);
}

/// unlink(2): the file lost `name`, which held it. It may end here.
#[cold]
pub fn shared_unlinked(object: Arc<ShmObject>, name: &str) {
    shared_lost_name(object);
    deliver(Key::shared_folder(), IN_DELETE, 0, name.as_bytes(), false);
}

fn shared_lost_name(object: Arc<ShmObject>) {
    deliver(Key::shared(&object), IN_ATTRIB, 0, &[], false);
}

/// rename(2) in /dev/shm, where the name `to` held `over` before.
#[cold]
pub fn shared_renamed(object: &ShmObject, from: &str, to: &str, over: Option<Arc<ShmObject>>) {
    let [from, to] = [from, to].map(|name| Side(Key::shared_folder(), name.as_bytes()));
    renamed(&from, &to, Key::shared(object), false, || over.into_iter().for_each(shared_lost_name));
}

/// The filesystem whose VNodes have this `mount`, or the one that a program serves,
/// left its last mount.
pub fn unmounted(mount: Option<usize>, user: Option<u64>) {
    if !wanted(ANY) {
        return;
    }
    let space = mount.map(|mount| mount as u64).or(user.map(|user| USER | user));
    for bucket in &WATCHES {
        loop {
            let found = bucket.lock().iter().find(|entry| Some(entry.watch.key.space) == space)
                .map(|entry| (entry.watch.clone(), entry.owner.clone()));
            let Some((watch, owner)) = found else { break };
            owner.end(&watch, Some(Event::plain(watch.wd, IN_UNMOUNT | isdir(watch.directory))));
        }
    }
}

/// Tell of `event` on a regular file by the name it was opened by.
#[cold]
pub fn named(mount: usize, ino: u64, name: Option<&HeldName>, event: u32) {
    if let Some(name) = name {
        let mut text = [0; 255];
        let (parent, len, unlinked) = name.entry(&mut text);
        if parent != 0 {
            deliver(Key::inode(mount, parent), event, 0, &text[..len], unlinked);
        }
    }
    deliver(Key::inode(mount, ino), event, 0, &[], false);
}

/// Tell of `event` on an open file in memory, by the name it was opened by.
#[cold]
pub fn shared(file: &ShmFile, event: u32) {
    if let Some(name) = file.name() {
        let mut text = [0; 255];
        let (_, len, unlinked) = name.entry(&mut text);
        deliver(Key::shared_folder(), event, 0, &text[..len], unlinked);
    }
    deliver(Key::shared(file.object()), event, 0, &[], false);
}

/// A call on the open file `entry` was `event`, when it succeeded.
#[inline(always)]
pub fn after(entry: &FileDescriptor, result: SyscallResult, event: u32) -> SyscallResult {
    if wanted(event) && matches!(result, SyscallResult::Ok(_)) {
        descriptor(entry, event);
    }
    result
}

/// `after`, when some bytes went.
#[inline(always)]
pub fn transferred(entry: &FileDescriptor, result: SyscallResult, event: u32) -> SyscallResult {
    if wanted(event) && matches!(result, SyscallResult::Ok(1..)) {
        contents(entry, event);
    }
    result
}

/// `after`, for fallocate(2), which goes by the open file as reads and writes do.
pub fn filled(entry: &FileDescriptor, result: SyscallResult) -> SyscallResult {
    if wanted(IN_MODIFY) && matches!(result, SyscallResult::Ok(_)) {
        contents(entry, IN_MODIFY);
    }
    result
}

#[cold]
fn contents(entry: &FileDescriptor, event: u32) {
    if shared_file(&entry.kind).is_none_or(ShmFile::tells) {
        descriptor(entry, event);
    }
}

/// The open file that a call works on, from the call's own look at the descriptor or
/// from its open. By the time that the call is told, another thread can have closed the
/// descriptor or put another file there, so it is not looked up again. It is kept only
/// while a watch asks for one of `events`.
pub struct Acted {
    events: u32,
    file: Option<FileDescriptor>,
}

impl Acted {
    #[inline(always)]
    pub fn new(events: u32) -> Self {
        Self { events, file: None }
    }

    /// The call works on `entry`. This may run under PROCESS_MANAGER, so a call that
    /// looks twice says so once.
    #[inline(always)]
    pub fn on(&mut self, entry: &FileDescriptor) {
        // A read of a terminal can last until long after a watch is made.
        let waits = |entry: &FileDescriptor| matches!(entry.kind, FdKind::Device(device) if device.is_terminal());
        if wanted(self.events) || self.events != 0 && waits(entry) {
            self.keep(entry);
        }
    }

    #[cold]
    fn keep(&mut self, entry: &FileDescriptor) {
        let untold = match entry.kind {
            FdKind::PipeRead(_) | FdKind::PipeWrite(_) | FdKind::Socket(_) | FdKind::Epoll(_) => true,
            // `piped` tells of what goes through it.
            FdKind::FifoRead(..) | FdKind::FifoWrite(..) | FdKind::FifoReadWrite(..) => {
                self.events & !(IN_ACCESS | IN_MODIFY) == 0
            }
            _ => false,
        };
        if !untold && self.file.is_none() {
            self.file = entry.try_snapshot().ok();
        }
    }

    /// The call has ended with `result`, and was `event` when some bytes went.
    #[inline(always)]
    pub fn transferred(&self, result: SyscallResult, event: u32) -> SyscallResult {
        match &self.file {
            Some(entry) => transferred(entry, result, event),
            None => result,
        }
    }

    /// `transferred`, for a call that is told also when no byte went.
    #[inline(always)]
    pub fn after(&self, result: SyscallResult, event: u32) -> SyscallResult {
        match &self.file {
            Some(entry) => after(entry, result, event),
            None => result,
        }
    }
}

/// Bytes went through the FIFO that `node` is: it alone hears of them.
#[cold]
pub fn piped(node: &VNode, event: u32) {
    deliver(Key::node(node), event, 0, &[], false);
}

/// Tell of `event` on an open file.
#[cold]
pub fn descriptor(entry: &FileDescriptor, event: u32) {
    if let FdKind::RegularFile(file) = &entry.kind {
        // Its open came before this.
        file.quiet.store(false, Ordering::Relaxed);
        return named(file.mount_id, file.inode_num, file.name.as_deref(), event);
    }
    if let Some(file) = shared_file(&entry.kind) {
        return shared(file, event);
    }
    let description = entry.open_description();
    let Some(place) = description.place(|| held(entry)) else { return };
    let piped = matches!(entry.kind, FdKind::FifoRead(..) | FdKind::FifoWrite(..) | FdKind::FifoReadWrite(..));
    if (piped || matches!(entry.kind, FdKind::Device(_))) && event & (IN_ACCESS | IN_MODIFY) != 0 {
        place.tell_own(event);
    } else {
        place.tell(event);
    }
}

/// open(2) gave the file `opened`, which the walk found at `place`; `cut` when
/// O_TRUNC emptied it.
#[cold]
pub fn opened(opened: &Acted, place: Option<Place>, cut: bool) {
    let Some(entry) = &opened.file else { return };
    let shared = shared_file(&entry.kind).is_some();
    if let (Some(mut place), false) = (place, shared || matches!(entry.kind, FdKind::RegularFile(_))) {
        if let FdKind::Directory(directory) = &entry.kind {
            let node = directory.lock().open.node.clone();
            place.kept = Some(node);
        }
        entry.open_description().place(|| Some(place));
    }
    descriptor(entry, IN_OPEN);
    let cuts = match &entry.kind {
        FdKind::RegularFile(_) => true,
        FdKind::Ipc(object) => shared || object.as_any().is::<crate::fs::ufs::file::UfsFile>(),
        _ => false,
    };
    if cut && cuts {
        descriptor(entry, IN_MODIFY);
    }
}

fn shared_file(kind: &FdKind) -> Option<&ShmFile> {
    let FdKind::Ipc(object) = kind else { return None };
    object.as_any().downcast_ref()
}

/// The last close of a description that is no regular file's, and no file's in memory.
/// Its place is known when a file was watched as it was opened or used.
#[cold]
pub fn closed(place: &Place, writes: bool) {
    place.tell(if writes { IN_CLOSE_WRITE } else { IN_CLOSE_NOWRITE });
}

/// Where an open file is that was opened while nothing was watched.
fn held(entry: &FileDescriptor) -> Option<Place> {
    match &entry.kind {
        FdKind::RegularFile(file) => Some(open_file(&file.open.node, file.name.as_deref())),
        FdKind::Directory(directory) => {
            let node = directory.lock().open.node.clone();
            let mut place = Place::own(Key::node(&node), true);
            place.kept = Some(node.clone());
            Some(match names::parent_name(&node) {
                Ok((parent, name)) => place.below(Some(Key::node(&parent)), &name),
                Err(_) => place,
            })
        }
        FdKind::FifoRead(_, _, fifo) | FdKind::FifoWrite(_, _, fifo) | FdKind::FifoReadWrite(_, _, fifo) => {
            let node = fifo.lock().handle.clone()?;
            Some(Place::own(Key::node(&node), false))
        }
        FdKind::ProcfsDirectory { path, .. } => Some(Place::generated(path.as_bytes(), true)),
        FdKind::DevfsDirectory => Some(Place::generated(b"/dev", true)),
        FdKind::Device(_) if entry.namespace_node.is_none() => {
            let path = crate::fs::procfs::fd_target(entry.try_snapshot().ok()?).ok()?;
            Some(Place::generated(&path, false))
        }
        kind => {
            if let Some((node, name)) = crate::syscall::fs::regular_file(entry) {
                return Some(open_file(node, name.map(|name| &**name)));
            }
            if let Some(file) = shared_file(kind) {
                let mut text = [0; 255];
                let len = file.name().map_or(0, |name| name.entry(&mut text).1);
                return Some(Place::shared(file.object(), &text[..len]));
            }
            let FdKind::Ipc(object) = kind else { return None };
            let file = object.as_any().downcast_ref::<crate::fs::ufs::file::UfsFile>()?;
            Some(Place::own(Key::user(file.mount, file.node), file.directory))
        }
    }
}

fn open_file(node: &VNode, name: Option<&HeldName>) -> Place {
    let place = Place::own(Key::node(node), false);
    let Some(name) = name else { return place };
    let mut text = [0; 255];
    let (parent, len, _) = name.entry(&mut text);
    place.below((parent != 0).then(|| Key::inode(node.mount, parent)), &text[..len])
}
