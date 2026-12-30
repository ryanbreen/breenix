//! Reader-side namespace of a deferred mount. The publisher owns the
//! checkpoint pin. Readers retain the base and copy the bounded edit suffix
//! while holding the overlay lock, then use the node store independently.
use super::super::{btree::NodeStore, deferred::SpaceBound};
use super::*;

pub(super) struct Overlay {
    pub(super) live: Mutex<Live>,
    pub(super) pins: Mutex<Pins>,
    pub(super) kept: Mutex<CacheIndex>,
    pub(super) reservations: SharedLedger,
}

#[derive(Default)]
pub(super) struct Pins {
    entries: OrderedMap<(u64, u64), PinEntry>,
    // An open that prepares a descriptor can reserve a slot across its
    // callback. Concurrent readers leave room for those outstanding slots.
    reserved: usize,
}

struct PinEntry {
    node: Weak<VNode>,
    // A directory descriptor or working directory, which keeps a removed
    // directory's last inode. Walks use the canonical node and can outlive
    // the lookup that found it.
    directory: Weak<VNode>,
    owner: usize,
}

impl Pins {
    pub(super) fn get(&self, key: (u64, u64)) -> Option<Arc<VNode>> {
        self.entries.get(&key)?.node.upgrade()
    }

    pub(super) fn has_open(&self, key: (u64, u64)) -> bool {
        self.entries.get(&key).is_some_and(|entry| entry.directory.strong_count() != 0)
    }

    pub(super) fn hold_directory(&mut self, node: &Arc<VNode>) -> Result<Arc<VNode>, Errno> {
        let entry = self.entries.get_mut(&(node.ino, node.incarnation)).ok_or(Errno(ENOENT))?;
        if let Some(held) = entry.directory.upgrade() { return Ok(held); }
        // A distinct Arc counts the application holds. Its backend pin keeps
        // the canonical walk node interned until the last hold goes away.
        let times = *node.times.lock();
        let held = Arc::try_new(node.reopen(times, node.clone())).map_err(|_| Errno(ENOMEM))?;
        entry.directory = Arc::downgrade(&held);
        Ok(held)
    }

    fn key_for(&self, clock: &Arc<TouchedTimes>) -> Option<&(u64, u64)> {
        self.entries.range((clock.ino, 0)..=(clock.ino, u64::MAX))
            .find_map(|(key, entry)| (entry.owner == Arc::as_ptr(clock) as usize).then_some(key))
    }

    pub(super) fn for_owner(&self, clock: &Arc<TouchedTimes>) -> Option<&Weak<VNode>> {
        Some(&self.entries.get(self.key_for(clock)?)?.node)
    }

    pub(super) fn reserve(&mut self) -> Result<(), Errno> {
        self.entries.reserve_inserts(self.reserved + 1).map_err(|_| Errno(ENOMEM))
    }

    pub(super) fn insert<W: Wait + 'static>(&mut self, node: &Arc<VNode>) {
        let pin = node.pin::<NodePin<W>>().expect("BreenFS node");
        self.entries.insert_reserved((node.ino, node.incarnation), PinEntry {
            node: Arc::downgrade(node),
            directory: Weak::new(),
            owner: Arc::as_ptr(&pin.touched) as usize,
        });
        pin.interned.store(true, Ordering::Relaxed);
    }

    pub(super) fn remove(&mut self, clock: &Arc<TouchedTimes>) -> Option<Weak<VNode>> {
        // A reopening can replace an expired weak pointer before its old
        // pin's destructor runs.
        let key = *self.key_for(clock)?;
        self.entries.remove(&key).map(|entry| entry.node)
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize { self.entries.len() }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool { self.entries.is_empty() }
}

pub(super) struct PinSlot<'a> {
    pins: &'a Mutex<Pins>,
    reserved: bool,
}

impl<'a> PinSlot<'a> {
    pub(super) fn reserve(pins: &'a Mutex<Pins>) -> Result<Self, Errno> {
        let mut table = pins.lock();
        table.reserve()?;
        table.reserved += 1;
        Ok(Self { pins, reserved: true })
    }

    pub(super) fn install<W: Wait + 'static>(mut self, table: &mut Pins, node: &Arc<VNode>) {
        table.reserved -= 1;
        self.reserved = false;
        table.insert::<W>(node);
    }
}

impl Drop for PinSlot<'_> {
    fn drop(&mut self) {
        if self.reserved {
            self.pins.lock().reserved -= 1;
        }
    }
}

impl Overlay {
    pub(super) fn new(base: Arc<Base>, reservations: SharedLedger) -> Result<Self, Errno> {
        let queue = EditQueue::with_slots(1).map_err(|_| Errno(ENOMEM))?;
        let mut retired = VecDeque::new();
        retired.try_reserve_exact(1).map_err(|_| Errno(ENOMEM))?;
        Ok(Self {
            live: Mutex::new(Live {
                base,
                queue,
                retired,
                provisional: false,
                empty_frozen: false,
                applied: None,
                legacy: false,
                failed: false,
            }),
            pins: Mutex::new(Pins::default()),
            kept: Mutex::new(CacheIndex::default()),
            reservations,
        })
    }
}

pub(super) struct Live {
    pub(super) base: Arc<Base>,
    pub(super) queue: EditQueue<Queued>,
    pub(super) retired: VecDeque<Queued>,
    pub(super) provisional: bool,
    pub(super) empty_frozen: bool,
    pub(super) applied: Option<u64>,
    pub(super) legacy: bool,
    pub(super) failed: bool,
}

impl Live {
    pub(super) fn view(&self) -> View {
        View {
            base: self.base.clone(),
            sealed: self
                .queue
                .sealed()
                .next()
                .map(|queued| queued.record.clone()),
            open: self.queue.open().next().map(|queued| queued.record.clone()),
        }
    }

    fn visible(&self) -> u64 {
        self.queue
            .open()
            .next()
            .or_else(|| self.queue.sealed().next())
            .map_or(self.base.installed, |queued| queued.record.seq)
    }

    fn sealed_sequence(&self) -> Option<u64> {
        self.queue.sealed().next().map(|queued| queued.record.seq)
    }

    pub(super) fn matches(&self, view: &View) -> bool {
        !self.legacy && Arc::ptr_eq(&self.base, &view.base) && self.visible() == view.visible()
    }

    pub(super) fn required_generation(&self, ino: Option<u64>) -> Option<u64> {
        self.queue.open().chain(self.queue.sealed()).find_map(|queued| {
            let record = &queued.record;
            ino.is_none_or(|ino| record.affects(ino))
                .then_some(record.generation)
        })
    }

    pub(super) fn birth_generation(&self, ino: u64) -> Option<u64> {
        self.queue.open().chain(self.queue.sealed()).find_map(|queued| {
            let record = &queued.record;
            (record.ino == ino && matches!(record.action, Action::Create))
                .then_some(record.child.created_generation)
        })
    }

    pub(super) fn install(
        &mut self,
        next: Arc<Base>,
        prefix: Option<u64>,
    ) -> (Arc<Base>, Option<Queued>) {
        let mut retired = None;
        if let Some(seq) = prefix {
            assert_eq!(
                self.queue.sealed().next().map(|queued| queued.record.seq),
                Some(seq)
            );
            assert_eq!(self.applied.take(), Some(seq));
            self.queue.retire(&mut self.retired);
            retired = self.retired.pop_front();
            let edit = retired.as_mut().expect("installed edit");
            edit.space.release();
            if let Some(data) = &mut edit.data_space {
                data.release();
            }
        }
        (core::mem::replace(&mut self.base, next), retired)
    }
}

pub(super) struct Base {
    pub(super) checkpoint: Superblock,
    pub(super) root: ops::NamespaceRoot,
    pub(super) installed: u64,
    pub(super) units: u64,
    pub(super) bound: Option<SpaceBound>,
    pub(super) successor_bound: bool,
    pub(super) _pin: GenerationPin,
}

/// One logical namespace change. The prepared parent and child post-images
/// travel with the binding so a reader never combines two sequences.
#[derive(Clone)]
pub(super) struct Record {
    pub(super) seq: u64,
    pub(super) generation: u64,
    pub(super) dir: u64,
    pub(super) name: [u8; 255],
    pub(super) len: u8,
    pub(super) ino: u64,
    pub(super) parent: Inode,
    pub(super) child: Inode,
    /// The new cookie, or a whiteout whose base cookie is resolved by apply.
    pub(super) cookie: Option<u64>,
    pub(super) action: Action,
    pub(super) birth_with_data: Option<Inode>,
}

#[derive(Clone)]
pub(super) enum Action {
    Create,
    Link,
    Unlink,
    Rename(Rename),
    Rmdir,
    Setattr(ops::SetAttr, Time),
}

#[derive(Clone)]
pub(super) struct Rename {
    pub(super) from_dir: u64,
    from: [u8; 255],
    len: u8,
    old_parent: Inode,
    pub(super) replaced: u64,
    pub(super) victim: Inode,
}

impl Rename {
    pub(super) fn from(&self) -> &[u8] { &self.from[..usize::from(self.len)] }
}

/// Only the worker queue and an attempt own funding. A reader can keep
/// the logical record after install without retaining the batch's credits.
pub(super) struct Queued {
    pub(super) record: Arc<Record>,
    pub(super) credits: Arc<Credits>,
    space: EditSpace,
    data_space: Option<EditSpace>,
}

impl Queued {
    pub(super) fn attempt(&self) -> Attempt {
        Attempt { record: self.record.clone(), credits: self.credits.clone() }
    }
}

pub(super) struct Attempt {
    pub(super) record: Arc<Record>,
    pub(super) credits: Arc<Credits>,
}

/// The queue owns the grant. A worker retry borrows the edit and memory
/// credits, and cannot return the space before install.
struct EditSpace {
    ledger: SharedLedger,
    grant: Option<Grant>,
}

impl EditSpace {
    fn reserve(mut ledger: SharedLedger, free: u64, blocks: u64) -> Result<Self, DeniedGrant> {
        let grant = ledger.reserve(free, blocks, Operation::Allocate)?;
        Ok(Self { ledger, grant: Some(grant) })
    }

    fn release(&mut self) {
        if let Some(grant) = self.grant.take() {
            self.ledger.release(grant);
        }
    }
}

impl Drop for EditSpace {
    fn drop(&mut self) {
        self.release();
    }
}

impl Record {
    pub(super) fn name(&self) -> &[u8] {
        &self.name[..usize::from(self.len)]
    }
    fn is_name(&self, dir: u64, name: &[u8]) -> bool {
        self.binding(dir, name).is_some()
    }

    fn binding(&self, dir: u64, name: &[u8]) -> Option<Option<u64>> {
        if self.len != 0 && self.dir == dir && self.name() == name {
            return Some(self.cookie.map(|_| self.ino));
        }
        if let Action::Rename(rename) = &self.action {
            if rename.from_dir == dir && rename.from() == name { return Some(None); }
        }
        None
    }

    pub(super) fn affects(&self, ino: u64) -> bool {
        self.ino == ino || self.dir == ino || matches!(&self.action,
            Action::Rename(rename) if rename.from_dir == ino || rename.replaced == ino)
    }
}

pub(super) struct View {
    pub(super) base: Arc<Base>,
    pub(super) sealed: Option<Arc<Record>>,
    pub(super) open: Option<Arc<Record>>,
}

impl View {
    fn newest_first(&self) -> impl Iterator<Item = &Record> {
        self.open
            .as_deref()
            .into_iter()
            .chain(self.sealed.as_deref())
    }

    pub(super) fn visible(&self) -> u64 {
        self.newest_first()
            .next()
            .map_or(self.base.installed, |record| record.seq)
    }

    pub(super) fn inode(&self, store: &impl NodeStore, ino: u64) -> Result<Inode, Errno> {
        for record in self.newest_first() {
            if record.dir == ino {
                return Ok(record.parent);
            }
            if record.ino == ino {
                return if matches!(record.action, Action::Rmdir) { Err(Errno(ENOENT)) }
                    else { Ok(record.child) };
            }
            if let Action::Rename(rename) = &record.action {
                if rename.from_dir == ino { return Ok(rename.old_parent); }
                if rename.replaced == ino { return Ok(rename.victim); }
            }
        }
        self.base.root.inode(store, ino).map_err(errno)
    }

    pub(super) fn directory(&self, store: &impl NodeStore, ino: u64) -> Result<Inode, Errno> {
        let inode = self.inode(store, ino)?;
        if kind(inode.mode)? != NodeKind::Directory {
            return Err(Errno(ENOTDIR));
        }
        Ok(inode)
    }

    pub(super) fn next_inode(&self) -> u64 {
        self.newest_first()
            .find(|record| matches!(record.action, Action::Create))
            .map_or(self.base.root.next_inode, |record| record.ino + 1)
    }

    pub(super) fn lookup(
        &self,
        store: &impl NodeStore,
        dir: u64,
        name: &[u8],
    ) -> Result<u64, Errno> {
        ops::valid_name(name).map_err(errno)?;
        self.directory(store, dir)?;
        if let Some(bound) = self.newest_first().find_map(|record| record.binding(dir, name)) {
            return bound.ok_or(Errno(ENOENT));
        }
        self.base
            .root
            .bucket(store, dir, name)
            .map_err(errno)?
            .into_iter()
            .find(|entry| entry.name == name)
            .map(|entry| entry.ino)
            .ok_or(Errno(ENOENT))
    }

    pub(super) fn check_bucket(
        &self,
        store: &impl NodeStore,
        dir: u64,
        name: &[u8],
    ) -> Result<(), Errno> {
        let hash = self.base.root.hash(name);
        let bytes: usize = self
            .base
            .root
            .bucket(store, dir, name)
            .map_err(errno)?
            .iter()
            .filter(|entry| {
                !self
                    .newest_first()
                    .any(|record| record.is_name(dir, &entry.name))
            })
            .map(|entry| 10 + entry.name.len())
            .sum();
        let added: usize = self
            .newest_first()
            .filter(|record| {
                record.dir == dir
                    && record.cookie.is_some()
                    && self.base.root.hash(record.name()) == hash
                    && !self
                        .newest_first()
                        .any(|newer| newer.seq > record.seq && newer.is_name(dir, record.name()))
            })
            .map(|record| 10 + usize::from(record.len))
            .sum();
        if bytes + added + 10 + name.len() > 6144 {
            return Err(Errno(ENOSPC));
        }
        Ok(())
    }

    pub(super) fn readdir(
        &self,
        store: &impl NodeStore,
        dir: u64,
        start: u64,
        sink: &mut dyn FnMut(DirName<'_>, u64) -> Result<bool, Errno>,
    ) -> Result<u64, Errno> {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let mut lap = crate::profile::Lap::start();
        self.directory(store, dir)?;
        let mut outcome = Ok(true);
        let mut cookie = start;
        let base = match self.base.root.inode(store, dir) {
            Ok(inode) => Some(inode),
            Err(ops::Error::ENOENT) => None,
            Err(error) => return Err(errno(error)),
        };
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        lap.lap(crate::profile::WORK_DENTS_DIRECTORY);
        if let Some(base) = base {
            self.base
                .root
                .visit_cookies(store, dir, base.next_index, start, &mut |next, entry| {
                    if self
                        .newest_first()
                        .any(|record| record.is_name(dir, &entry.name))
                    {
                        return true;
                    }
                    outcome = record_kind(entry.kind).and_then(|kind| {
                        sink(DirName { ino: entry.ino, kind, name: &entry.name }, next)
                    });
                    if outcome == Ok(true) {
                        cookie = next;
                    }
                    outcome == Ok(true)
                })
                .map_err(errno)?;
        }
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        lap.lap(crate::profile::WORK_DENTS_VISIT);
        outcome?;
        if outcome == Ok(false) {
            return Ok(cookie);
        }
        // Cookies assigned by predecessors are smaller than any successor
        // cookie; both are after all cookies present on the installed base.
        for record in self
            .sealed
            .iter()
            .chain(self.open.iter())
            .filter(|record| record.dir == dir)
        {
            let Some(index) = record.cookie.filter(|&index| index >= cookie.max(2)) else {
                continue;
            };
            if self
                .newest_first()
                .any(|newer| newer.seq > record.seq && newer.is_name(dir, record.name()))
            {
                continue;
            }
            let entry = DirName {
                ino: record.ino,
                kind: kind(record.child.mode)?,
                name: record.name(),
            };
            if !sink(entry, index + 1)? {
                break;
            }
            cookie = index + 1;
        }
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        lap.lap(crate::profile::WORK_DENTS_RECORDS);
        Ok(cookie)
    }
}

/// The next base's lifetime storage and registration are funded before
/// freeze can publish. A parked generation keeps both for its retry.
pub(super) struct BaseSlot {
    storage: Arc<core::mem::MaybeUninit<Base>>,
    pin: GenerationPin,
}

impl BaseSlot {
    pub(super) fn new(device: &Arc<DeviceMounts>, generation: u64) -> Result<Self, Errno> {
        checkpoint::persistent(|| {
            let storage = Arc::<Base>::try_new_uninit().map_err(|_| Errno(ENOMEM))?;
            let pin = device.pin(generation)?;
            Ok(Self { storage, pin })
        })
    }

    pub(super) fn finish<W: Wait + 'static>(
        self,
        files: &FilesView<W>,
        checkpoint: &Superblock,
        installed: u64,
    ) -> Arc<Base> {
        // Certification is optional. A future admission uses the exact
        // path if the new checkpoint is outside the staged envelope.
        let (bound, successor_bound) = files.namespace_bound().unwrap_or((None, false));
        let (_, units) = files.free_capacity();
        let mut storage = self.storage;
        Arc::get_mut(&mut storage)
            .expect("private base slot")
            .write(Base {
                checkpoint: checkpoint.clone(),
                root: files.namespace_root(),
                installed,
                units,
                bound,
                successor_bound,
                _pin: self.pin,
            });
        // SAFETY: the unique storage was initialized just above.
        unsafe { storage.assume_init() }
    }
}

struct Draft {
    ino: u64,
    parent: Inode,
    child: Inode,
    cookie: Option<u64>,
    action: Action,
}

impl Draft {
    fn create<W: Wait + 'static>(
        view: &View,
        store: &CachedNodeStore<'static, W>,
        dir: u64,
        name: &[u8],
        inode: Inode,
        at: Time,
    ) -> Result<Self, Errno> {
        let mut parent = view.directory(store, dir)?;
        view.check_bucket(store, dir, name)?;
        let cookie = Some(parent.next_index);
        parent.next_index = parent.next_index.checked_add(1).ok_or(Errno(EMLINK))?;
        parent.size = parent.size.checked_add(1).ok_or(Errno(EIO))?;
        let kind = ops::inode_kind(inode.mode).map_err(errno)?;
        if kind == 2 {
            parent.nlink = parent.nlink.checked_add(1).ok_or(Errno(EMLINK))?;
        }
        parent.mtime = at;
        parent.ctime = at;
        let ino = view.next_inode();
        if !(16..u64::MAX).contains(&ino) {
            return Err(Errno(EMLINK));
        }
        let generation = view.base.checkpoint.generation + 1 + u64::from(view.sealed.is_some());
        let child = ops::created_inode(inode, kind, dir, None, at, generation);
        Ok(Self {
            ino,
            parent,
            child,
            cookie,
            action: Action::Create,
        })
    }
}

pub(super) enum Edit<'a> {
    Create(Inode, bool),
    CreateOpen(NodeKind, &'a dyn Fn(NodeAttrs) -> Result<InodeAttrs, Errno>),
    Unlink(&'a dyn Fn(NodeAttrs, u64, InodeAttrs) -> Result<(), Errno>),
    Rmdir(&'a dyn Fn(NodeAttrs, u64, InodeAttrs) -> Result<(), Errno>),
    Link(u64, &'a LinkCheck<'a>),
    Rename(u64, &'a [u8], RenameMode, &'a RenameCheck<'a>),
    Setattr(SetAttr),
}

impl Edit<'_> {
    fn stage<W: Wait + 'static>(
        &self,
        view: &View,
        store: &CachedNodeStore<'static, W>,
        dir: u64,
        name: &[u8],
        pins: &Mutex<Pins>,
    ) -> Result<Option<Draft>, Errno> {
        if matches!(self, Edit::Create(_, false)) {
            return Ok(None);
        }
        let at = now();
        if let Edit::Setattr(attrs) = self {
            let mut inode = match view.inode(store, dir) {
                // The exact path knows a removed directory that is still held.
                Err(Errno(ENOENT)) => return Ok(None),
                inode => inode?,
            };
            if attrs.expected.is_some_and(|expected| {
                expected != InodeAttrs::new(inode.mode, inode.uid, inode.gid).with_acl(inode.acl as u8)
            }) {
                return Err(Errno(EAGAIN));
            }
            let attrs = inode_changes(*attrs);
            ops::apply_attrs(&mut inode, &attrs, at).map_err(errno)?;
            return Ok(Some(Draft { ino: dir, parent: inode, child: inode, cookie: None,
                action: Action::Setattr(attrs, at) }));
        }
        ops::valid_name(name).map_err(errno)?;
        let lookup = view.lookup(store, dir, name);
        match self {
            Edit::Unlink(check) => {
                let ino = lookup?;
                let mut child = view.inode(store, ino)?;
                if kind(child.mode)? == NodeKind::Directory {
                    return Err(Errno(EISDIR));
                }
                let mut parent = view.directory(store, dir)?;
                check(attributes(dir, parent)?, ino, attributes(ino, child)?.attrs)?;
                crate::fs::attrs::inode_flags::may_change(child.flags).map_err(Errno)?;
                child.nlink = child.nlink.checked_sub(1).ok_or(Errno(EIO))?;
                child.ctime = at;
                parent.size = parent.size.checked_sub(1).ok_or(Errno(EIO))?;
                parent.mtime = at;
                parent.ctime = at;
                Ok(Some(Draft {
                    ino,
                    parent,
                    child,
                    cookie: None,
                    action: Action::Unlink,
                }))
            }
            Edit::Rmdir(check) => {
                let ino = lookup?;
                let mut parent = view.directory(store, dir)?;
                let child = view.directory(store, ino)?;
                check(attributes(dir, parent)?, ino, attributes(ino, child)?.attrs)?;
                crate::fs::attrs::inode_flags::may_change(child.flags).map_err(Errno)?;
                if child.size != 0 {
                    return Err(Errno(ENOTEMPTY));
                }
                // The exact path keeps a held directory's last inode.
                if pins.lock().has_open((ino, child.created_generation)) {
                    return Ok(None);
                }
                parent.size = parent.size.checked_sub(1).ok_or(Errno(EIO))?;
                parent.nlink = parent.nlink.checked_sub(1).ok_or(Errno(EIO))?;
                parent.mtime = at;
                parent.ctime = at;
                Ok(Some(Draft { ino, parent, child, cookie: None, action: Action::Rmdir }))
            }
            Edit::Rename(from_dir, from, mode, check) => {
                if *mode != RenameMode::Replace { return Ok(None); }
                let ino = view.lookup(store, *from_dir, from)?;
                let replaced = match lookup {
                    Ok(replaced) if replaced != ino => replaced,
                    Ok(_) | Err(Errno(ENOENT)) => return Ok(None),
                    Err(error) => return Err(error),
                };
                let mut child = view.inode(store, ino)?;
                let mut victim = view.inode(store, replaced)?;
                // Directory moves keep the exact ancestor and held-directory checks.
                if kind(child.mode)? == NodeKind::Directory || kind(victim.mode)? == NodeKind::Directory {
                    return Ok(None);
                }
                let mut old_parent = view.directory(store, *from_dir)?;
                let mut parent = view.directory(store, dir)?;
                check(attributes(*from_dir, old_parent)?, attributes(dir, parent)?,
                    attributes(ino, child)?, Some(attributes(replaced, victim)?))?;
                // An overwrite removes the existing destination from this
                // bucket before inserting the new binding of the same length.
                let cookie = Some(parent.next_index);
                parent.next_index = parent.next_index.checked_add(1).ok_or(Errno(EMLINK))?;
                old_parent.size = old_parent.size.checked_sub(1).ok_or(Errno(EIO))?;
                if *from_dir == dir { parent.size = old_parent.size; }
                old_parent.mtime = at;
                old_parent.ctime = at;
                parent.mtime = at;
                parent.ctime = at;
                child.ctime = at;
                victim.ctime = at;
                victim.nlink = victim.nlink.checked_sub(1).ok_or(Errno(EIO))?;
                let mut source = [0; 255];
                source[..from.len()].copy_from_slice(from);
                Ok(Some(Draft { ino, parent, child, cookie, action: Action::Rename(Rename {
                    from_dir: *from_dir, from: source, len: from.len() as u8, old_parent, replaced, victim,
                }) }))
            }
            Edit::Link(ino, check) => {
                let mut child = view.inode(store, *ino)?;
                if child.nlink == 0 {
                    return Err(Errno(ENOENT));
                }
                if kind(child.mode)? == NodeKind::Directory {
                    return Err(Errno(EPERM));
                }
                let mut parent = view.directory(store, dir)?;
                check(attributes(dir, parent)?, attributes(*ino, child)?)?;
                vacant(lookup)?;
                view.check_bucket(store, dir, name)?;
                let cookie = Some(parent.next_index);
                parent.next_index = parent.next_index.checked_add(1).ok_or(Errno(EMLINK))?;
                parent.size = parent.size.checked_add(1).ok_or(Errno(EIO))?;
                parent.mtime = at;
                parent.ctime = at;
                child.nlink = child.nlink.checked_add(1).ok_or(Errno(EMLINK))?;
                child.ctime = at;
                Ok(Some(Draft { ino: *ino, parent, child, cookie, action: Action::Link }))
            }
            create => {
                vacant(lookup)?;
                let inode = match create {
                    Edit::Create(inode, _) => *inode,
                    Edit::CreateOpen(kind, check) => {
                        let parent = view.directory(store, dir)?;
                        let attrs = check(attributes(dir, parent)?)?;
                        let bits = match kind {
                            NodeKind::Regular => 0o100000,
                            NodeKind::Socket => 0o140000,
                            _ => return Err(Errno(EOPNOTSUPP)),
                        };
                        Inode {
                            mode: bits | (attrs.mode & 0o7777),
                            uid: attrs.uid.number(),
                            gid: attrs.gid.number(),
                            ..Inode::default()
                        }
                    }
                    _ => unreachable!(),
                };
                Draft::create(view, store, dir, name, inode, at).map(Some)
            }
        }
    }
}

fn vacant(lookup: Result<u64, Errno>) -> Result<(), Errno> {
    match lookup {
        Err(Errno(ENOENT)) => Ok(()),
        Err(error) => Err(error),
        Ok(_) => Err(Errno(EEXIST)),
    }
}

/// Owns the provisional name, inode and queue slot across the callback.
/// The visible sequence advances only when the callback succeeds.
pub(super) struct Provisional<'a> {
    readers: &'a Overlay,
    signal: &'a CommitSignal,
    wake_worker: bool,
}

impl<'a> Provisional<'a> {
    pub(super) fn for_empty_freeze(readers: &'a Overlay, signal: &'a CommitSignal) -> Self {
        Self {
            readers,
            signal,
            wake_worker: false,
        }
    }
}

impl Drop for Provisional<'_> {
    fn drop(&mut self) {
        self.readers.live.lock().provisional = false;
        self.signal.wake_waiters();
        if self.wake_worker {
            self.signal.worker.wake();
        }
    }
}

impl<W: Wait + 'static> BreenFs<W> {
    pub(super) fn new_overlay(
        inner: &Mount<W>,
        state: &mut MountState<W>,
    ) -> Result<Arc<Overlay>, Errno> {
        let base = BaseSlot::new(&inner.mounted_root.device, state.durable.generation)?.finish(
            &state.files.files,
            &state.durable,
            0,
        );
        let overlay = Arc::try_new(Overlay::new(base, state.reservations.clone())?)
            .map_err(|_| Errno(ENOMEM))?;
        state.overlay = Some(overlay.clone());
        Ok(overlay)
    }

    fn deferred_store(&self, view: &View) -> CachedNodeStore<'static, W> {
        self.inner.cache.store(
            self.inner.device.clone(),
            &view.base.checkpoint,
            &self.inner.decoded,
        )
    }

    pub(super) fn latch_overlay(&self) {
        if let Some(readers) = self.inner.overlay.get() {
            readers.live.lock().failed = true;
        }
    }

    fn deferred_readers(&self, ino: u64) -> Option<&Overlay> {
        // The installed overlay base certifies only the untagged namespace.
        // Tagged lookups use Files' existing tree selection and attach lifetime.
        if ino & ops::TREE_TAGS != 0 {
            return None;
        }
        self.inner.overlay.get().map(Arc::as_ref)
    }

    /// Whether `readdir_deferred` answers for `ino`.
    pub(super) fn has_deferred_readers(&self, ino: u64) -> bool {
        self.deferred_readers(ino).is_some_and(|readers| !readers.live.lock().legacy)
    }

    pub(super) fn read_deferred<T>(
        &self,
        ino: u64,
        read: impl Fn(&View, &CachedNodeStore<'static, W>) -> Result<T, Errno>,
    ) -> Option<Result<T, Errno>> {
        let readers = self.deferred_readers(ino)?;
        loop {
            let view = {
                let live = readers.live.lock();
                if live.legacy {
                    return None;
                }
                live.view()
            };
            let value = read(&view, &self.deferred_store(&view));
            if readers.live.lock().matches(&view) {
                return Some(value);
            }
        }
    }

    pub(super) fn readdir_deferred(
        &self,
        dir: u64,
        cookie: u64,
        sink: &mut dyn FnMut(DirName<'_>, u64) -> Result<bool, Errno>,
    ) -> Option<Result<u64, Errno>> {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let mut lap = crate::profile::Lap::start();
        let view = {
            let live = self.deferred_readers(dir)?.live.lock();
            if live.legacy {
                return None;
            }
            live.view()
        };
        let store = self.deferred_store(&view);
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        lap.lap(crate::profile::WORK_DENTS_VIEW);
        Some(view.readdir(&store, dir, cookie, sink))
    }

    pub(super) fn open_deferred(
        &self,
        ino: u64,
        name: Option<&[u8]>,
    ) -> Option<Result<Arc<VNode>, Errno>> {
        let readers = self.deferred_readers(ino)?;
        loop {
            let view = {
                let live = readers.live.lock();
                if live.legacy {
                    return None;
                }
                live.view()
            };
            let store = self.deferred_store(&view);
            let binding = (|| {
                let ino = match name {
                    Some(name) => view.lookup(&store, ino, name)?,
                    None => ino,
                };
                let inode = view.inode(&store, ino)?;
                if inode.nlink == 0 {
                    return Err(Errno(ENOENT));
                }
                Ok((ino, inode))
            })();
            #[cfg(test)]
            if binding.is_ok() {
                super::super::preempt::context::observe(
                    super::super::preempt::context::Event::BeforeOpenPin,
                );
            }
            let (bound, inode) = match binding {
                Ok(binding) => binding,
                Err(_) if !readers.live.lock().matches(&view) => continue,
                Err(error) => return Some(Err(error)),
            };
            let key = (bound, inode.created_generation);
            let mut pins = readers.pins.lock();
            {
                let live = readers.live.lock();
                if !live.matches(&view) {
                    continue;
                }
                if let Some(node) = pins.get(key) {
                    return Some(Ok(node));
                }
            }
            let node = pins.reserve().and_then(|()| {
                let cached = readers.kept.lock().get(&bound)
                    .filter(|kept| kept.incarnation == inode.created_generation)
                    .map(|kept| kept.map.clone());
                self.new_node(bound, inode, view.base.checkpoint.generation, cached)
            });
            let live = readers.live.lock();
            if !live.matches(&view) {
                continue;
            }
            if let Ok(node) = &node {
                pins.insert::<W>(node);
            }
            return Some(node);
        }
    }

    pub(super) fn admit_namespace(
        &self,
        dir: u64,
        name: &[u8],
        edit: Edit<'_>,
        mut prepare: Option<&mut dyn FnMut(Arc<VNode>) -> Result<(), Errno>>,
    ) -> Result<Result<u64, ExactAdmission<'_, W>>, Errno> {
        let readers = self.inner.overlay.get().expect("deferred namespace mount");
        let booted = dir & ops::TREE_TAGS == 0
            && !matches!(edit, Edit::Link(ino, _) | Edit::Rename(ino, ..) if ino & ops::TREE_TAGS != 0);
        let root_frozen = || booted && self.inner.root_frozen.load(Ordering::Acquire);
        let credit = match edit {
            // The one-leaf certificate covers these point edits, including
            // the extra ORPHAN insertion for last-link removal.
            Edit::Link(..) | Edit::Unlink(_) | Edit::Rename(..) | Edit::Rmdir(_) => EditCredit::LINK,
            Edit::Setattr(_) => EditCredit::SETATTR,
            _ => EditCredit::CREATE,
        };
        let mut credits = None;
        let mut funding_refused = false;
        loop {
            let observed = self.inner.signal.epoch();
            let view = {
                let live = readers.live.lock();
                if live.failed || root_frozen() {
                    return Err(Errno(EROFS));
                }
                (!live.legacy).then(|| live.view())
            };
            // A tagged directory takes the ordered exact path, which
            // allocates from the applicable v1 root's inode high-water mark.
            let staged = view.as_ref().filter(|_| booted).map_or(Ok(None), |view| {
                edit.stage(view, &self.deferred_store(view), dir, name, &readers.pins)
            });
            let mut live = readers.live.lock();
            if live.failed || root_frozen() {
                return Err(Errno(EROFS));
            }
            if let Some(view) = &view {
                // Seal preserves visibility but changes which generation
                // will materialize a new inode. Revalidate both cuts.
                if !live.matches(view)
                    || live.sealed_sequence() != view.sealed.as_ref().map(|record| record.seq)
                {
                    continue;
                }
            } else if !live.legacy {
                continue;
            }
            let staged = staged?;
            if live.provisional || live.empty_frozen {
                drop(live);
                self.mutation_wait(CostOp::Create, observed, None)?;
                continue;
            }
            let bound = live
                .base
                .bound
                .filter(|_| live.sealed_sequence().is_none() || live.base.successor_bound);
            let free = live.base.checkpoint.free_blocks;
            let held = free.saturating_sub(readers.reservations.available(free))
                .saturating_sub(live.queue.charged_blocks());
            let capacity = Capacity { blocks: free, units: live.base.units }.after_legacy(held);
            let tickets = view.as_ref().map_or(0, |view| u64::MAX - view.next_inode());
            let draft = match staged {
                Some(draft) if !funding_refused && live.queue.can_append(credit, capacity, bound, tickets) => draft,
                _ if live.queue.begin_exact() => return Ok(Err(ExactAdmission(self))),
                _ => {
                    drop(live);
                    self.mutation_wait(CostOp::Create, observed, None)?;
                    continue;
                }
            };
            let Some(funded) = credits.take() else {
                drop(live);
                match Deferred::fund() {
                    Ok(funded) => credits = Some(funded),
                    Err(_) => funding_refused = true,
                }
                continue;
            };
            let demand = bound.and_then(|bound| bound.price(credit)).expect("admission price");
            let space = match EditSpace::reserve(readers.reservations.clone(), free, demand.blocks) {
                Ok(space) => space,
                Err(_) => {
                    if live.queue.begin_exact() {
                        return Ok(Err(ExactAdmission(self)));
                    }
                    drop(live);
                    self.mutation_wait(CostOp::Create, observed, None)?;
                    continue;
                }
            };
            let seq = live.visible().checked_add(1).ok_or(Errno(EIO))?;
            let epoch = live.base.checkpoint.generation;
            let generation = epoch + 1 + u64::from(live.sealed_sequence().is_some());
            live.provisional = true;
            drop(live);
            let ticket = Provisional {
                readers,
                signal: &self.inner.signal,
                wake_worker: true,
            };
            let mut owned_name = [0; 255];
            owned_name[..name.len()].copy_from_slice(name);
            let record = Arc::try_new(Record {
                seq,
                generation,
                dir,
                name: owned_name,
                len: name.len() as u8,
                ino: draft.ino,
                parent: draft.parent,
                child: draft.child,
                cookie: draft.cookie,
                action: draft.action,
                birth_with_data: None,
            })
            .map_err(|_| Errno(ENOMEM))?;
            let slot = prepare.as_ref().map(|_| PinSlot::reserve(&readers.pins)).transpose()?;
            let node = if let Some(prepare) = prepare.as_mut() {
                let node = self.new_node(draft.ino, draft.child, epoch, None)?;
                node.map.note_change(draft.child.created_generation);
                if readers.live.lock().failed || root_frozen() {
                    return Err(Errno(EROFS));
                }
                prepare(node.clone())?;
                Some(node)
            } else {
                None
            };
            let removing_dir = matches!(record.action, Action::Rmdir);
            let mut pins = (node.is_some() || removing_dir).then(|| readers.pins.lock());
            let mut live = readers.live.lock();
            if live.failed || root_frozen() {
                return Err(Errno(EROFS));
            }
            if removing_dir
                && pins.as_ref().expect("directory pin exclusion").has_open((draft.ino, draft.child.created_generation))
            {
                // Held since it was staged: stage it again, for the exact path.
                continue;
            }
            assert_eq!(live.visible() + 1, seq);
            if live
                .queue
                .append(
                    Queued {
                        record,
                        credits: funded,
                        space,
                        data_space: None,
                    },
                    credit,
                    capacity,
                    bound,
                    tickets,
                )
                .is_err()
            {
                unreachable!("provisional edit lost its reserved queue slot");
            }
            // ROOT_FREEZE takes this same exclusion before raising the
            // flag. Count the accepted edit before exposing its record.
            debug_assert!(booted);
            self.inner.root_unlocked_changes.fetch_add(1, Ordering::SeqCst);
            if let Some(((slot, pins), node)) = slot.zip(pins.as_mut()).zip(node.as_ref()) {
                slot.install::<W>(pins, node);
            }
            self.inner.signal.requested.store(true, Ordering::Release);
            drop(live);
            drop(pins);
            drop(ticket);
            return Ok(Ok(draft.ino));
        }
    }

    pub(super) fn write_deferred_birth(
        &self, node: &VNode, req: WriteReq, bytes: &[u8],
    ) -> Result<Option<WriteResult>, Errno> {
        let Some(readers) = self.deferred_readers(node.ino) else { return Ok(None) };
        let offset = req.at.offset(0)?;
        let Some(end) = offset.checked_add(bytes.len() as u64)
            .filter(|end| *end <= req.limit && *end <= BLOCK_SIZE as u64)
        else { return Ok(None) };
        if bytes.is_empty() {
            return Ok(None);
        }
        let birth = {
            let live = readers.live.lock();
            let record = live.queue.open().next().map(|entry| entry.record.clone());
            record
        };
        let Some(birth) = birth.filter(|entry| {
            matches!(entry.action, Action::Create) && entry.ino == node.ino
                && entry.child.created_generation == node.incarnation
                && entry.child.mode & 0o170000 == 0o100000 && entry.birth_with_data.is_none()
                && entry.child.flags & crate::fs::attrs::inode_flags::FIXED == 0
        }) else { return Ok(None) };
        let Ok(credits) = Deferred::fund_for_nodes(Deferred::NODES + 120) else {
            return Ok(None);
        };
        let mut changed = (*birth).clone();
        changed.seq = changed.seq.checked_add(1).ok_or(Errno(EIO))?;
        changed.birth_with_data = Some(changed.child);
        changed.child.size = end;
        changed.child.nblocks = 1;
        changed.child.mtime = now();
        changed.child.ctime = changed.child.mtime;
        if req.clear_setid {
            changed.child.mode &= !content_privilege(changed.child.mode);
        }
        let Ok(changed) = Arc::try_new(changed) else { return Ok(None) };

        let _io = node.map.io_exclusive();
        refuse_disk_file(node)?;
        let mut state = self.admit(BLOCK_SIZE as u64, CostOp::Write)?;
        let space = {
            let mut live = readers.live.lock();
            if live.failed || self.inner.root_frozen.load(Ordering::Acquire) {
                return Err(Errno(EROFS));
            }
            if live.legacy || live.provisional || live.sealed_sequence().is_some()
                || live.queue.open_for_update().is_none_or(|entry| !Arc::ptr_eq(&entry.record, &birth))
            {
                return Ok(None);
            }
            // One data block can break a four-block unit. The edit retains
            // the larger disk grant until the same install as the birth.
            const BLOCKS: u64 = 1 + 4 * 120;
            let free = live.base.checkpoint.free_blocks;
            let held = free.saturating_sub(readers.reservations.available(free));
            if live.base.units.saturating_sub(held.div_ceil(4)) < 121 {
                return Ok(None);
            }
            let Ok(space) = EditSpace::reserve(readers.reservations.clone(), free, BLOCKS) else {
                return Ok(None);
            };
            live.provisional = true;
            space
        };
        let provisional = Provisional {
            readers, signal: &self.inner.signal, wake_worker: true,
        };

        node.map.prepare_write(offset, bytes.len()).map_err(|_| Errno(ENOMEM))?;
        state.reserve_dirty(node.ino)?;
        let write = node.map.prepare_cache_write(0, 1, |_| false, |_, _| {
            // The reserved birth has no prior data or extents.
            Ok(())
        })?;
        let open = state.dirty.get_mut(&node.ino).expect("reserved dirty entry");
        open.pages.reserve_shares(0, write.len())?;
        open.cache = Some(node.map.downgrade());
        state.dirty_nodes.insert_reserved(node.ino);
        let generation = birth.child.created_generation;
        let sizing = node.sizing();
        sizing.publish(end);
        *node.times.lock() = attributes(node.ino, changed.child)?.times;
        drop(sizing);
        let count = bytes.len();
        let written = write.publish(&node.map, generation, |_, page| {
            page[offset as usize..end as usize].copy_from_slice(bytes);
        });
        state.share_pages(node.ino, written);

        let previous = {
            let mut live = readers.live.lock();
            let entry = live.queue.open_for_update().expect("reserved data slice");
            let previous = (core::mem::replace(&mut entry.record, changed),
                core::mem::replace(&mut entry.credits, credits));
            entry.data_space = Some(space);
            self.inner.root_unlocked_changes.fetch_add(1, Ordering::SeqCst);
            previous
        };
        self.inner.signal.requested.store(true, Ordering::Release);
        drop(state);
        drop(provisional);
        drop(previous);
        Ok(Some(WriteResult { offset, bytes: count, limited: false }))
    }
}
