//! Generation preparation and ordered publication (design section 2.5).
//! The mount closes a generation under its lock, then publishes without it.
use super::preempt::preemption_point;
use super::{
    btree::{self, NodeStore},
    crc32c,
    format::{
        self, BlockPtr, Root, Superblock,
        BLOCK_SIZE, NODE_SIZE,
    },
    ordered::{OrderedMap, OrderedSet},
    txn::Transaction,
};
use crate::block::{
    cache::{BufferCache, PressureWait, Wait, WriteGroup, RUN_BYTES},
    BlockDevice, BlockError,
};
use alloc::{
    collections::BTreeMap,
    sync::Arc,
    vec::Vec,
};
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};

#[cfg(any(feature = "breenfs_commit_window", feature = "breenfs_corrupt_inject"))]
#[path = "commit_faults.rs"]
pub(super) mod faults;

// Opt-in host observation; absent from kernel builds and inactive in other tests.
#[cfg(test)]
pub mod publication_measurement {
    extern crate std;
    use alloc::vec::Vec;
    #[derive(Default)]
    pub struct Counts {
        pub staged: Vec<(u64, u8)>,
        pub files_views: usize,
        pub view_records: usize,
    }
    std::thread_local! {
        static COUNTS: core::cell::RefCell<Option<Counts>> = const { core::cell::RefCell::new(None) };
    }
    pub fn start() { COUNTS.with(|c| *c.borrow_mut() = Some(Counts::default())); }
    pub fn take() -> Counts { COUNTS.with(|c| c.borrow_mut().take().unwrap()) }
    pub(super) fn prepared(nodes: impl Iterator<Item = (u64, u8)>) {
        COUNTS.with(|c| {
            if let Some(c) = c.borrow_mut().as_mut() {
                assert!(c.staged.is_empty(), "one preparation per publication");
                c.staged = nodes.collect();
            }
        });
    }
    pub(crate) fn files_view(records: usize) {
        COUNTS.with(|c| {
            if let Some(c) = c.borrow_mut().as_mut() {
                c.files_views += 1;
                c.view_records += records;
            }
        });
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    EIO,
    BlockRead(BlockError),
    NodeRead(btree::ReadFailure),
    UuidMismatch,
    NoGeneration,
    InvalidGeneration,
    ReadOnly,
}
impl From<format::Error> for Error {
    fn from(error: format::Error) -> Self {
        match error {
            format::Error::NoMemory => Self::BlockRead(BlockError::OutOfMemory),
            _ => Self::EIO,
        }
    }
}
impl From<btree::Error> for Error {
    fn from(error: btree::Error) -> Self {
        match error {
            btree::Error::Read(failure) => Self::NodeRead(failure),
            _ => Self::EIO,
        }
    }
}

/// Completion receipt for fsync callers joining the current generation.
/// The adapter may park a thread while completion is pending.
pub struct FsyncWaiter {
    generation: u64,
    status: AtomicU8,
}
impl FsyncWaiter {
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn result(&self) -> Option<Result<(), Error>> {
        match self.status.load(Ordering::Acquire) {
            0 => None,
            1 => Some(Ok(())),
            _ => Some(Err(Error::EIO)),
        }
    }
}

pub struct Committer {
    durable: Superblock,
    failed: bool,
    open_generation: u64,
    in_flight: bool,
    waiters: Vec<Arc<FsyncWaiter>>,
    pending_scrub: Option<(u64, u64)>,
    // The journal fields the next prepared superblock carries (v2 design 2):
    // region start, length and the first entry sequence after it.
    journal: Option<format::JournalFields>,
}
impl Committer {
    /// Publish generation 1 from an unpublished formatter template. Generation
    /// 0 is an in-memory sentinel; publication increments it before encoding.
    pub fn format(mut template: Superblock) -> Self {
        template.generation = 0;
        Self::new(template)
    }
    /// Construct only after writable recovery has cleared abandoned slots.
    pub fn new(durable: Superblock) -> Self {
        Self {
            open_generation: durable.generation.saturating_add(1),
            in_flight: false,
            durable,
            failed: false,
            waiters: Vec::new(),
            pending_scrub: None,
            journal: None,
        }
    }
    /// The journal region and where the entries that apply on top of the
    /// next prepared generation start (v2 design 2.2, 3.7).
    pub fn set_journal(&mut self, fields: format::JournalFields) {
        self.journal = Some(fields);
    }
    /// The durable superblock's journal fields, when it has a region.
    pub fn durable_journal(&self) -> Option<format::JournalFields> {
        self.durable.journal()
    }
    /// Whether a generation is between freeze and install.
    pub fn in_flight(&self) -> bool {
        self.in_flight
    }
    /// Queue a completed durable walk for the next generation prepared.
    pub fn record_scrub(&mut self, generation: u64, errors: u64) {
        self.pending_scrub = Some((generation, errors));
    }
    /// Whether a completed walk waits for the next generation prepared.
    pub fn scrub_waits(&self) -> bool {
        self.pending_scrub.is_some()
    }
    pub fn read_only(&self) -> bool {
        self.failed || self.durable.ro_compat & !format::RO_COMPAT_KNOWN != 0
    }
    /// The generation a receipt taken now would name.
    pub fn open_generation(&self) -> u64 {
        self.open_generation
    }
    fn new_waiter(&self) -> FsyncWaiter {
        FsyncWaiter {
            generation: self.open_generation,
            status: AtomicU8::new(if self.read_only() { 2 } else { 0 }),
        }
    }
    /// A receipt for the open generation; a refused allocation returns no receipt.
    pub fn waiter(&mut self) -> Option<Arc<FsyncWaiter>> {
        self.try_waiter(|receipt| Arc::try_new(receipt).ok())
    }
    pub fn try_waiter(
        &mut self,
        allocate: impl FnOnce(FsyncWaiter) -> Option<Arc<FsyncWaiter>>,
    ) -> Option<Arc<FsyncWaiter>> {
        let w = allocate(self.new_waiter())?;
        if !self.read_only() {
            self.waiters.try_reserve(1).ok()?;
            self.waiters.push(w.clone());
        }
        Some(w)
    }
    /// `data` contains private extents, keyed by their starting breenfs block.
    /// The transaction owns their allocated REF records and per-block CRCs.
    pub fn commit<S: NodeStore, D: DataRuns>(
        &mut self,
        device: &dyn BlockDevice,
        txn: &mut Transaction<'_, S>,
        data: &D,
    ) -> Result<Superblock, Error> {
        self.committing(|mount| {
            // A bare transaction edits no file tree: it keeps no trim.
            let prepared = mount.prepare(device, txn, data, super::ops::TrimMark::default(), &OrderedMap::new())?;
            prepared.write_direct(device, data)?;
            Ok(prepared.sb)
        })
    }
    pub(crate) fn commit_files<S: NodeStore>(
        &mut self,
        device: &dyn BlockDevice,
        files: &mut super::ops::Files<'_, S>,
    ) -> Result<Superblock, Error> {
        self.commit_files_trimming(device, files, true)
    }
    /// `commit_files`, running a pending trim's batch only when `trim` is set.
    /// Mount recovery reclaims orphans without one and leaves the trim to
    /// the mounted writer's publications (review M6).
    pub(crate) fn commit_files_trimming<S: NodeStore>(
        &mut self,
        device: &dyn BlockDevice,
        files: &mut super::ops::Files<'_, S>,
        trim: bool,
    ) -> Result<Superblock, Error> {
        self.committing(|mount| {
            let mut trimmed = None;
            files.prepare_commit_trimming(u64::MAX, trim.then_some(&mut trimmed), super::ops::TRIM_BATCH).map_err(|_| Error::EIO)?;
            Self::write_prepared(mount, device, files)
        })
    }
    /// `commit_files_trimming` for a view whose `prepare_commit_trimming`
    /// the caller has already run: mount recovery prepares its orphan
    /// deletion first, so a space refusal comes before any device write
    /// (DEV-268(1)).
    pub(crate) fn commit_prepared_files<S: NodeStore>(
        &mut self,
        device: &dyn BlockDevice,
        files: &mut super::ops::Files<'_, S>,
    ) -> Result<Superblock, Error> {
        self.committing(|mount| Self::write_prepared(mount, device, files))
    }
    fn write_prepared<S: NodeStore>(
        mount: &FrozenCommit,
        device: &dyn BlockDevice,
        files: &mut super::ops::Files<'_, S>,
    ) -> Result<Superblock, Error> {
        let trims = files.trim_mark();
        let (txn, data, written) = files.commit_buffers();
        let prepared = mount.prepare(device, txn, data, trims, written)?;
        prepared.write_direct(device, data)?;
        Ok(prepared.sb)
    }
    fn committing(
        &mut self,
        operation: impl FnOnce(&FrozenCommit) -> Result<Superblock, Error>,
    ) -> Result<Superblock, Error> {
        if self.failed {
            return Err(Error::EIO);
        }
        if self.read_only() {
            return Err(Error::ReadOnly);
        }
        let result = operation(&FrozenCommit {
            generation: self.open_generation,
            durable: self.durable.clone(),
            scrub: self.pending_scrub,
            journal: self.journal,
            waiters: Vec::new(),
        });
        match &result {
            Ok(sb) => {
                self.durable = sb.clone();
                self.pending_scrub = None;
                self.open_generation = sb.generation.saturating_add(1);
            }
            Err(_) => self.failed = true,
        }
        let status = if result.is_ok() { 1 } else { 2 };
        for w in self.waiters.drain(..) {
            w.status.store(status, Ordering::Release);
        }
        result
    }
    /// Freeze the open generation N (E24 coordinator 601(3)): the receipt
    /// boundary advances here, not in preparation. Waiters registered before
    /// this call wait for N; later ones wait for N+1. Constant work: a counter,
    /// a superblock copy and one waiter-list swap.
    pub fn freeze(&mut self) -> Result<FrozenCommit, Error> {
        if self.read_only() {
            return Err(Error::EIO);
        }
        if self.in_flight {
            return Err(Error::InvalidGeneration);
        }
        let generation = self.open_generation;
        self.open_generation = generation.checked_add(1).ok_or(Error::EIO)?;
        self.in_flight = true;
        Ok(FrozenCommit {
            generation,
            durable: self.durable.clone(),
            scrub: self.pending_scrub.take(),
            journal: self.journal,
            waiters: core::mem::take(&mut self.waiters),
        })
    }
    /// Install N under the mount exclusion (601(4)): constant work. The
    /// publication wakes N's receipts after releasing the exclusion.
    /// N's superblock and the flush after it completed: N is the durable
    /// generation. The returned witness is the only key to reusing the v2
    /// journal region (journal.rs `retire`, design 3.5).
    pub fn install(&mut self, sb: &Superblock) -> Installed {
        self.in_flight = false;
        self.durable = sb.clone();
        Installed { generation: sb.generation, journal_head: sb.journal_head }
    }
    /// N could not be published. N+1 can no longer commit: fail the mount
    /// and N+1's receipts; the publication fails N's after the exclusion.
    pub fn abandon(&mut self) {
        self.in_flight = false;
        self.fail();
    }
    pub fn fail(&mut self) {
        self.failed = true;
        for waiter in self.waiters.drain(..) {
            preemption_point();
            waiter.status.store(2, Ordering::Release);
        }
    }
}

/// Witness that checkpoint `generation` is durable and installed. Its
/// fields are private to this module: only `Committer::install` makes one.
#[must_use = "an install's witness retires the v2 journal's older entries"]
pub struct Installed {
    generation: u64,
    journal_head: u64,
}
impl Installed {
    pub fn generation(&self) -> u64 {
        self.generation
    }
    /// The ring position the installed checkpoint's entries start at.
    pub fn journal_head(&self) -> u64 {
        self.journal_head
    }
}

/// Generation N between freeze and install, owned by its publication. Its
/// preparation needs no committer or mount state (E24 coordinator 597/601).
pub struct FrozenCommit {
    generation: u64,
    durable: Superblock,
    scrub: Option<(u64, u64)>,
    journal: Option<format::JournalFields>,
    waiters: Vec<Arc<FsyncWaiter>>,
}
impl FrozenCommit {
    pub fn generation(&self) -> u64 {
        self.generation
    }
    /// The published superblock N's preparation reads beneath its private
    /// nodes: N-1's.
    pub fn durable(&self) -> &Superblock {
        &self.durable
    }
    /// Run commit steps 1-2 on frozen N, without mount exclusion. N's private
    /// data moves into the result; N's receipts stay here until install.
    pub fn prepare_settled_files<S: NodeStore>(
        &self,
        device: &dyn BlockDevice,
        files: &mut super::ops::Files<'_, S>,
    ) -> Result<PreparedCommit, Error> {
        let trims = files.trim_mark();
        let (txn, data, written) = files.commit_buffers();
        let mut prepared = self.prepare(device, txn, data, trims, written)?;
        prepared.data = core::mem::take(data);
        prepared.written = core::mem::take(written);
        Ok(prepared)
    }
    /// Report N's result to the receipts registered before its freeze. The
    /// publication calls this after releasing the mount exclusion (601(4)).
    pub fn wake(&self, result: Result<(), Error>) {
        let status = if result.is_ok() { 1 } else { 2 };
        for waiter in &self.waiters {
            preemption_point();
            waiter.status.store(status, Ordering::Release);
        }
    }
    /// Prepare N's nodes and superblock. A private data run must match its
    /// REF's kind, generation and length, and its bytes the REF's CRCs.
    /// `written` has the length in bytes of each run that `WriteStream` wrote
    /// before.
    pub(super) fn prepare<S: NodeStore, D: DataRuns>(
        &self,
        device: &dyn BlockDevice,
        txn: &mut Transaction<'_, S>,
        data: &D,
        trims: super::ops::TrimMark,
        written: &OrderedMap<u64, usize>,
    ) -> Result<PreparedCommit, Error> {
        let generation = self.generation;
        if txn.generation() != generation || self.durable.total_blocks > partition_blocks(device)? {
            return Err(Error::EIO);
        }
        // Step 1: N is frozen and owned by its publication; no mount
        // exclusion covers this deferred-space fixpoint (E24 coordinator 597).
        txn.begin_preparation();
        let space_root = txn.settle().map_err(txn_error)?;
        let base_free = if self.durable.generation == 0 {
            self.durable.total_blocks - 28
        } else {
            self.durable.free_blocks
        };
        let mut sb = self.durable.clone();
        if let Some((walked, errors)) = self.scrub {
            sb.last_scrub_generation = walked;
            sb.last_scrub_errors = errors;
        }
        if let Some(fields) = self.journal {
            sb.incompat |= format::INCOMPAT_JOURNAL;
            sb.journal_start = fields.start;
            sb.journal_blocks = fields.blocks;
            sb.journal_seq = fields.seq;
            sb.journal_head = fields.head;
            sb.journal_record = fields.record;
        }
        sb.generation = generation;
        sb.slot = (generation % 4) as u8;
        sb.ring = 0;
        sb.next_root_id = sb.next_root_id.max(txn.next_root_id());
        sb.free_blocks = txn.free_blocks(base_free).ok_or(Error::EIO)?;
        // INODE_FLAGS and POSIX_ACL: once a stored inode needs one, it stays set.
        sb.incompat |= trims.incompat;
        let view = txn.view();
        // ro_compat TRIM is set while some root holds a TRIM item (review C2).
        // The roots are read only when a trim could have reached a root the
        // writer does not index: the bit was set, or a trim existed in this
        // generation, for instance before a snapshot copied it.
        let trimmed = trims.pending || ((trims.seen || self.durable.ro_compat & format::RO_COMPAT_TRIM != 0)
            && super::ops::any_trim(&view, space_root).map_err(|error| match error {
                super::ops::Error::ENOMEM => Error::BlockRead(BlockError::OutOfMemory),
                super::ops::Error::Metadata(failure) => Error::NodeRead(failure),
                _ => Error::EIO,
            })?);
        sb.ro_compat = sb.ro_compat & !format::RO_COMPAT_TRIM
            | if trimmed { format::RO_COMPAT_TRIM } else { 0 };
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let check_step = crate::profile::Step::enter(crate::profile::CK_DATA_CHECK);
        // live_data names each allocation once.
        let mut expected_data = 0;
        for (start, length) in txn.live_data() {
            preemption_point();
            let r = super::space::reference(&view, space_root, start, length)
                .map_err(space_error)?.ok_or(Error::EIO)?;
            let size = r.crcs.len() * BLOCK_SIZE;
            if r.kind != 3 || r.alloc_generation != generation || length != r.crcs.len() as u64 {
                return Err(Error::EIO);
            }
            // The drain computed a written run's CRCs from its bytes, or from
            // the run they were copied from when FREE space split it
            // (`place_extent`), and handed them to the device in the same
            // exclusive hold (`WriteStream::write_placed`), with no code between
            // that writes them. The device has the checksummed bytes, and the
            // copy is gone (DEV-329(3)).
            if let Some(&bytes) = written.get(&start) {
                if bytes != size {
                    return Err(Error::EIO);
                }
            } else {
                let run = data.run(start)?;
                let bytes = run.as_ref();
                if bytes.len() != size {
                    return Err(Error::EIO);
                }
                let mut expected = r.crcs.into_iter();
                crc32c::for_each_block(bytes.as_chunks::<BLOCK_SIZE>().0, |crc| {
                    if expected.next() == Some(crc) { Ok(()) } else { Err(Error::EIO) }
                })?;
            }
            expected_data += 1;
        }
        if expected_data != data.count() + written.len() {
            return Err(Error::EIO);
        }
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        drop(check_step);
        if self.durable.generation == 0 && sb.free_blocks < sb.global_reserve {
            return Err(Error::EIO);
        }
        // The fixpoint owns decoded nodes. Resolve only this generation's
        // pointers and write their final bytes once, in dependency order.
        // Each map is reserved before it is filled: a refusal is ENOMEM with
        // the transaction settled and no block written (DEV-88(3)).
        #[cfg(test)]
        publication_measurement::prepared(txn.writes().map(|(&addr, node)| (addr, node.header.tree)));
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let encode_step = crate::profile::Step::enter(crate::profile::CK_ENCODE);
        let refused = |_| Error::BlockRead(BlockError::OutOfMemory);
        let count = txn.writes().inspect(|_| preemption_point()).count();
        let mut nodes = OrderedMap::new();
        nodes.reserve_inserts(count).map_err(refused)?;
        for (&addr, node) in txn.writes() {
            preemption_point();
            nodes.insert_reserved(addr, node.clone());
        }
        let mut filled = OrderedMap::new();
        filled.reserve_inserts(count).map_err(refused)?;
        let mut visiting = OrderedSet::new();
        visiting.reserve_inserts(count).map_err(refused)?;
        sb.space_root = fill(space_root, &mut nodes, &mut filled, &mut visiting,
            generation, self.durable.fs_uuid)?;
        // A private FS node retained as DEAD still owns outgoing references.
        while let Some((_, node)) = nodes.first_key_value() {
            preemption_point();
            fill(node.private_ptr(), &mut nodes, &mut filled, &mut visiting,
                generation, self.durable.fs_uuid)?;
        }
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        drop(encode_step);
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let _ranges = crate::profile::Step::enter(crate::profile::CK_RANGES);
        // Validate ranges before issuing step 3, including disjoint node/data
        // extents. Allocation/reuse itself is owned by txn.rs and space.rs.
        let mut end = 20;
        let mut ranges = Vec::new();
        ranges.try_reserve_exact(filled.len() + data.count() + written.len()).map_err(|_| Error::BlockRead(BlockError::OutOfMemory))?;
        ranges.extend(filled.iter().map(|(&addr, encoded)| (addr, encoded.bytes.len()))
            .chain(data.runs())
            .chain(written.iter().map(|(&addr, &bytes)| (addr, bytes)))
            .inspect(|_| preemption_point()));
        ranges.sort_unstable_by(|a, b| { preemption_point(); a.cmp(b) });
        for (addr, len) in ranges {
            preemption_point();
            if len == 0 || len % BLOCK_SIZE != 0 || addr < end {
                return Err(Error::EIO);
            }
            end = addr
                .checked_add((len / BLOCK_SIZE) as u64)
                .ok_or(Error::EIO)?;
            if end > sb.total_blocks - 4 {
                return Err(Error::EIO);
            }
        }
        Ok(PreparedCommit {
            sb,
            nodes: filled,
            data: OrderedMap::new(),
            written: OrderedMap::new(),
            formatting: self.durable.generation == 0,
            installed: AtomicBool::new(false),
        })
    }
}

/// Chains a publication keeps outstanding (DEV-312(3)): half of the MMIO
/// virtio-blk driver's 16 chain slots, so foreground requests (a journal
/// fsync) keep the other half.
pub const STREAM_CHAINS: usize = 8;

/// How many bytes of drained runs a publication holds back, to join short
/// ones into one request. A commit's memory for data is this, the run that it
/// drains, and `RUN_BYTES`, however much was written: with `swapd` waiting for
/// it, it has the memory set aside for swap and no more.
const MOST_HELD: usize = 4 * RUN_BYTES;

/// A publication's data writes, kept in flight while the worker drains and
/// prepares (DEV-312(3); NOTES.md, "The commit worker's pipeline"). At most
/// `STREAM_CHAINS` chains are outstanding, and a full stream waits for its
/// oldest. A failure is kept for `finish`, which waits for each chain and
/// runs before the data FLUSH; dropping the stream waits for each chain
/// too, so no chain outlives the publication that started it.
pub struct WriteStream<'a, W: Wait> {
    cache: &'a BufferCache<W>,
    device: &'a dyn BlockDevice,
    chains: [Option<crate::block::WriteTicket>; STREAM_CHAINS],
    oldest: usize,
    outstanding: usize,
    failed: Option<BlockError>,
    // The runs that `write_placed` holds back, and their bytes.
    held: Vec<u64>,
    held_bytes: usize,
}

impl<'a, W: Wait> WriteStream<'a, W> {
    pub fn new(cache: &'a BufferCache<W>, device: &'a dyn BlockDevice) -> Self {
        Self {
            cache,
            device,
            chains: [const { None }; STREAM_CHAINS],
            oldest: 0,
            outstanding: 0,
            failed: None,
            held: Vec::new(),
            held_bytes: 0,
        }
    }

    /// Write the runs that the drain has placed since the last call, and free
    /// their copies. Where the device starts writes, a run of `RUN_BYTES` goes at
    /// once. The others are held back up to `MOST_HELD` bytes and go together,
    /// through `joined`; `write_streamed` writes what is held at the end.
    ///
    /// ENOMEM is for a retry of the preparation. Another failure is kept for
    /// `finish`, as no superblock follows it.
    pub(super) fn write_placed<S: NodeStore>(
        &mut self,
        files: &mut super::ops::Files<'_, S>,
        joined: &mut Vec<u8>,
    ) -> Result<(), super::ops::Error> {
        while let Some(addr) = files.take_placed() {
            // The probe picks the run to change once all are placed.
            if cfg!(feature = "breenfs_corrupt_inject") {
                continue;
            }
            files.reserve_written(1)?;
            let Some(bytes) = files.staged_run(addr) else { continue };
            if bytes.len() >= RUN_BYTES && self.device.max_started_write_bytes() != 0 {
                self.write_early(addr, bytes)?;
                files.release_run(addr);
            } else {
                self.held.try_reserve(1).map_err(|_| super::ops::Error::ENOMEM)?;
                self.held.push(addr);
                self.held_bytes += bytes.len();
            }
        }
        if self.held_bytes <= MOST_HELD {
            return Ok(());
        }
        files.reserve_written(self.held.len())?;
        self.held.sort_unstable();
        let mut held = core::mem::take(&mut self.held);
        let mut join = Join::new(joined, true);
        for &addr in &held {
            preemption_point();
            if let Some(bytes) = files.staged_run(addr) {
                join.add(addr, bytes, |addr, bytes| self.write_early(addr, bytes))?;
            }
        }
        join.end(|addr, bytes| self.write_early(addr, bytes))?;
        for addr in held.drain(..) {
            preemption_point();
            files.release_run(addr);
        }
        self.held = held;
        self.held_bytes = 0;
        Ok(())
    }

    fn write_early(&mut self, addr: u64, bytes: &[u8]) -> Result<(), super::ops::Error> {
        if self.failed.is_none() {
            let _ = self.write(addr, bytes);
        }
        match self.failed {
            Some(BlockError::OutOfMemory) => Err(super::ops::Error::ENOMEM),
            _ => Ok(()),
        }
    }

    /// Start writing `bytes`, whole blocks, at block `addr`, a started chain
    /// at a time, through the cache's ordering (`start_uncached`). A device
    /// that writes synchronously is written as before the stream: a write
    /// window (or `RUN_BYTES`) per `write_uncached` call.
    fn write(&mut self, addr: u64, bytes: &[u8]) -> Result<(), BlockError> {
        let sector = self.device.block_size();
        if sector == 0 || BLOCK_SIZE % sector != 0 || bytes.len() % sector != 0 {
            return Err(*self.failed.get_or_insert(BlockError::IoError));
        }
        let mut block = addr * (BLOCK_SIZE / sector) as u64;
        let chain = self.device.max_started_write_bytes() / sector * sector;
        if chain == 0 {
            let window = self.device.max_write_window_bytes() / sector * sector;
            for run in bytes.chunks(if window == 0 { RUN_BYTES } else { window }) {
                preemption_point();
                self.cache.write_uncached(self.device, block, run)
                    .map_err(|error| *self.failed.get_or_insert(error))?;
                block += (run.len() / sector) as u64;
            }
            return Ok(());
        }
        for piece in bytes.chunks(chain) {
            preemption_point();
            if self.outstanding == STREAM_CHAINS {
                self.finish_oldest();
            }
            match self.cache.start_uncached(self.device, block, piece) {
                Ok(Some(ticket)) => {
                    self.chains[(self.oldest + self.outstanding) % STREAM_CHAINS] = Some(ticket);
                    self.outstanding += 1;
                }
                Ok(None) => {}
                Err(error) => return Err(*self.failed.get_or_insert(error)),
            }
            block += (piece.len() / sector) as u64;
        }
        Ok(())
    }

    fn finish_oldest(&mut self) {
        let Some(ticket) = self.chains[self.oldest].take() else { return };
        self.oldest = (self.oldest + 1) % STREAM_CHAINS;
        self.outstanding -= 1;
        if let Err(error) = self.cache.finish_uncached(self.device, ticket) {
            self.failed.get_or_insert(error);
        }
    }

    /// Wait for each chain; the first failure since the stream began.
    pub fn finish(&mut self) -> Result<(), BlockError> {
        while self.outstanding > 0 {
            preemption_point();
            self.finish_oldest();
        }
        self.failed.take().map_or(Ok(()), Err)
    }
}

/// Joins adjacent runs that are shorter than `RUN_BYTES`, up to that size, in
/// a buffer that is empty before and after.
struct Join<'b> {
    buffer: &'b mut Vec<u8>,
    addr: u64,
    /// Without memory for the buffer, each run is written as it is.
    joins: bool,
}

impl<'b> Join<'b> {
    fn new(buffer: &'b mut Vec<u8>, short: bool) -> Self {
        buffer.clear();
        let joins = buffer.capacity() >= RUN_BYTES || (short && buffer.try_reserve_exact(RUN_BYTES).is_ok());
        Self { buffer, addr: 0, joins }
    }

    /// The run at `addr`, which follows the ones before it.
    fn add<E>(&mut self, addr: u64, bytes: &[u8], mut write: impl FnMut(u64, &[u8]) -> Result<(), E>) -> Result<(), E> {
        if !self.joins {
            return write(addr, bytes);
        }
        let follows = self.addr + (self.buffer.len() / BLOCK_SIZE) as u64 == addr;
        if !self.buffer.is_empty() && !(follows && self.buffer.len() + bytes.len() <= RUN_BYTES) {
            self.end(&mut write)?;
        }
        if bytes.len() >= RUN_BYTES {
            return write(addr, bytes);
        }
        if self.buffer.is_empty() {
            self.addr = addr;
        }
        self.buffer.extend_from_slice(bytes);
        Ok(())
    }

    fn end<E>(&mut self, mut write: impl FnMut(u64, &[u8]) -> Result<(), E>) -> Result<(), E> {
        if !self.buffer.is_empty() {
            write(self.addr, self.buffer)?;
            self.buffer.clear();
        }
        Ok(())
    }
}

impl<W: Wait> Drop for WriteStream<'_, W> {
    fn drop(&mut self) {
        while self.outstanding > 0 {
            self.finish_oldest();
        }
    }
}

/// Prepared G: immutable nodes and data, also the backing view from which the
/// publication builds G's next Files view. Receipts stay with FrozenCommit.
pub struct PreparedCommit {
    sb: Superblock,
    nodes: OrderedMap<u64, EncodedNode>,
    data: OrderedMap<u64, super::ops::StagedRun>,
    // The data runs that the drain wrote, by their length in bytes.
    written: OrderedMap<u64, usize>,
    formatting: bool,
    installed: AtomicBool,
}

/// One immutable encoding and the cache retirement stamp for its location.
pub struct EncodedNode {
    pub(super) ptr: BlockPtr,
    pub(super) bytes: Vec<u8>,
    // Accessed under DecodedNodes' lock. The pending batch bounds the
    // lifetime of this per-location stamp.
    retired_by: AtomicU64,
}

impl EncodedNode {
    fn new(ptr: BlockPtr, bytes: Vec<u8>) -> Self {
        Self { ptr, bytes, retired_by: AtomicU64::new(0) }
    }

    /// Check under the decoded-cache lock before admitting this encoding.
    pub fn was_overwritten(&self) -> bool {
        self.ptr.generation < self.retired_by.load(Ordering::Relaxed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublicationStep {
    Stage,
    DataWrite,
    DataFlush,
    SuperblockWrite,
    SuperblockFlush,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PublicationError {
    pub step: PublicationStep,
    pub block_error: BlockError,
}

impl PublicationError {
    /// Whether the publication can be made again from its start: a request was
    /// refused before the device took it, and no superblock was written yet.
    pub(super) fn runs_again(&self) -> bool {
        matches!(self.step, PublicationStep::DataWrite | PublicationStep::DataFlush) && btree::ReadCause::from(self.block_error).refused()
    }
}

/// How often a refused superblock write is made again. One ring can hold the
/// new superblock by then, so the publication cannot start over.
const SUPERBLOCK_TRIES: usize = 64;

/// Make a superblock write, or the flush after it, again while it is refused
/// before the device takes it.
fn superblock_request<W: Wait>(
    cache: &BufferCache<W>, device: &dyn BlockDevice, mut request: impl FnMut() -> Result<(), BlockError>,
) -> Result<(), BlockError> {
    for _ in 0..SUPERBLOCK_TRIES {
        match request() {
            Err(error) if btree::ReadCause::from(error).refused() => {}
            result => return result,
        }
        preemption_point();
        let _ = cache.relieve_publication_pressure(device);
    }
    request()
}

impl PreparedCommit {
    #[cfg(test)]
    pub(super) fn adoption_fixture(generation: u64, nodes: impl IntoIterator<Item = (BlockPtr, Vec<u8>)>) -> Arc<Self> {
        let mut map = OrderedMap::new();
        for (ptr, bytes) in nodes {
            assert!(map.try_insert(ptr.addr, EncodedNode::new(ptr, bytes)).is_ok());
        }
        Arc::new(Self {
            sb: Superblock { generation, ..Superblock::default() },
            nodes: map,
            data: OrderedMap::new(),
            written: OrderedMap::new(),
            formatting: false,
            installed: AtomicBool::new(false),
        })
    }

    pub fn superblock(&self) -> &Superblock {
        &self.sb
    }
    pub fn mark_installed(&self) {
        self.installed.store(true, Ordering::Release);
    }

    /// Whether a private view may still answer from the prepared buffers.
    pub fn is_pending(&self) -> bool {
        !self.installed.load(Ordering::Acquire)
    }

    /// Stamp overlapping encodings under the decoded-cache lock before writes.
    pub fn stamp_overwritten_by(&self, later: &Self) {
        let generation = later.sb.generation;
        if generation > self.sb.generation {
            for encoded in self.adoption_nodes() {
                if later.overwrites_node(encoded.ptr.addr) {
                    encoded.retired_by.fetch_max(generation, Ordering::Relaxed);
                }
            }
        }
    }

    /// Iterate the encoder output together with its cache retirement stamps.
    pub fn adoption_nodes(&self) -> impl Iterator<Item = &EncodedNode> {
        self.nodes.values()
    }

    pub fn node(&self, addr: u64) -> Option<&[u8]> {
        self.nodes.get(&addr).map(|encoded| encoded.bytes.as_slice())
    }
    /// Final pointers and the immutable encoder output submitted to the device.
    pub(super) fn encoded_nodes(&self) -> impl Iterator<Item = (BlockPtr, &[u8])> + '_ {
        self.adoption_nodes().map(|encoded| (encoded.ptr, encoded.bytes.as_slice()))
    }
    /// Whether this publication writes any block of a cached four-block node.
    /// Preparation has already checked that the write ranges are disjoint.
    pub fn overwrites_node(&self, addr: u64) -> bool {
        let node_blocks = (NODE_SIZE / BLOCK_SIZE) as u64;
        let end = addr.saturating_add(node_blocks);
        self.nodes.range(..end).next_back().is_some_and(|(&start, _)| start + node_blocks > addr)
            || self.data.range(..end).next_back().is_some_and(|(&start, bytes)| {
                start + (bytes.len() / BLOCK_SIZE) as u64 > addr
            })
            || self.written.range(..end).next_back().is_some_and(|(&start, &bytes)| {
                start + (bytes / BLOCK_SIZE) as u64 > addr
            })
    }
    pub(super) fn write_direct(
        &self,
        device: &dyn BlockDevice,
        data: &impl DataRuns,
    ) -> Result<(), Error> {
        for (addr, bytes) in self.encoded_nodes().map(|(ptr, bytes)| (ptr.addr, bytes)).chain(data.pending_writes()) {
            write(device, addr, bytes)?;
        }
        device.flush().map_err(|_| Error::EIO)?;
        let sectors_per_slot = BLOCK_SIZE / device.block_size();
        let whole_slot = device.max_single_write_bytes() >= BLOCK_SIZE;
        self.superblocks(|addr, bytes| {
            if whole_slot {
                device
                    .write_blocks(addr * sectors_per_slot as u64, sectors_per_slot, bytes)
                    .map_err(|_| Error::EIO)
            } else {
                write(device, addr, bytes)
            }
        })?;
        device.flush().map_err(|_| Error::EIO)
    }
    /// Node buffers are staged under the hold group and submitted in bounded
    /// batches when the cache fills; data runs are written straight through.
    /// No superblock is issued until those writes complete and the data flush
    /// succeeds. A publication error returns immediately, without erasure.
    pub fn write_cached<W: Wait>(
        &self,
        cache: &BufferCache<W>,
        device: &dyn BlockDevice,
        group: &WriteGroup,
        joined: &mut Vec<u8>,
        #[cfg(feature = "breenfs_commit_window")]
        window: Option<faults::Window>,
        #[cfg(feature = "breenfs_corrupt_inject")]
        injection: Option<(&faults::Injection, u64)>,
    ) -> Result<(), PublicationError> {
        let mut stream = WriteStream::new(cache, device);
        self.write_streamed(
            cache, device, group, joined, &mut stream,
            #[cfg(feature = "breenfs_commit_window")]
            window,
            #[cfg(feature = "breenfs_corrupt_inject")]
            injection,
        )
    }
    /// `write_cached` with the data runs that the drain has not written through
    /// `stream` before (DEV-312(3)); the stream's chains, and the runs started
    /// here through it, complete before the data FLUSH.
    #[allow(clippy::too_many_arguments)]
    pub fn write_streamed<W: Wait>(
        &self,
        cache: &BufferCache<W>,
        device: &dyn BlockDevice,
        group: &WriteGroup,
        joined: &mut Vec<u8>,
        stream: &mut WriteStream<'_, W>,
        #[cfg(feature = "breenfs_commit_window")]
        window: Option<faults::Window>,
        #[cfg(feature = "breenfs_corrupt_inject")]
        injection: Option<(&faults::Injection, u64)>,
    ) -> Result<(), PublicationError> {
        use PublicationStep::*;
        let at = |step| move |block_error| PublicationError { step, block_error };
        let sector = device.block_size();
        if !matches!(group, WriteGroup::Hold(_)) || sector == 0 || BLOCK_SIZE % sector != 0 {
            return Err(at(Stage)(BlockError::IoError));
        }
        let write_window = device.max_write_window_bytes() / sector * sector;
        let run_bytes = if write_window == 0 { RUN_BYTES } else { write_window };
        // Protected checkpoint encodings already occupy the workspace.
        // Submit through the existing cache-ordered uncached path so a
        // cache hit after install cannot keep part of that workspace loan.
        #[cfg(any(test, target_os = "none", target_os = "breenix"))]
        let checkpoint = super::checkpoint::using_scratch();
        #[cfg(not(any(test, target_os = "none", target_os = "breenix")))]
        let checkpoint = false;
        let mut uncached = checkpoint;
        let mut write_range = |start: u64, bytes: &[u8]| {
            let mut staged = 0;
            for (i, bytes) in bytes.chunks_exact(sector).enumerate() {
                preemption_point();
                if uncached {
                    break;
                }
                let stage = || cache.write(device, group.clone(), start + i as u64, bytes);
                let mut result = stage();
                if result == Err(BlockError::OutOfMemory) {
                    cache.submit(device, group).wait().map_err(at(DataWrite))?;
                    preemption_point();
                    result = stage();
                    if result == Err(BlockError::OutOfMemory)
                        && cache.relieve_publication_pressure(device) != PressureWait::Unavailable
                    {
                        result = stage();
                    }
                }
                if result == Err(BlockError::OutOfMemory) {
                    uncached = true;
                    break;
                }
                result.map_err(at(DataWrite))?;
                staged = i + 1;
            }
            if uncached {
                // The batch above has completed. Write the remaining bytes
                // without another copy when peer buffers keep the cache full.
                let mut block = start + staged as u64;
                for run in bytes[staged * sector..].chunks(run_bytes) {
                    preemption_point();
                    cache.write_uncached(device, block, run).map_err(at(DataWrite))?;
                    block += (run.len() / sector) as u64;
                }
            }
            Ok::<(), PublicationError>(())
        };
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let nodes_step = crate::profile::Step::enter(crate::profile::CK_NODES);
        for (ptr, bytes) in self.encoded_nodes() {
            preemption_point();
            write_range(ptr.addr * (BLOCK_SIZE / sector) as u64, bytes)?;
        }
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        drop(nodes_step);
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let data_step = crate::profile::Step::enter(crate::profile::CK_DATA);
        // File data does not enter the block cache (docs/plans/e3-page-cache.md
        // 11.3, 14). Each run of it goes to the device under the cache's
        // admission, which orders it with the staged nodes and retires any
        // stale copy of its blocks; the group's submit and the data flush
        // below still precede the superblock writes. Join adjacent short
        // extents up to RUN_BYTES. Large extents use their prepared bytes
        // directly. Each goes through `stream`, a chain at a time with
        // several chains in flight. The drain has written the other runs.
        #[cfg(feature = "breenfs_corrupt_inject")]
        let write_data = |start: u64, bytes: &[u8]| {
            let mut block = start;
            for run in bytes.chunks(run_bytes) {
                preemption_point();
                cache.write_uncached(device, block, run).map_err(at(DataWrite))?;
                block += (run.len() / sector) as u64;
            }
            Ok::<(), PublicationError>(())
        };
        let mut join = Join::new(joined, self.data.iter().any(|(_, bytes)| bytes.len() < RUN_BYTES));
        for (&addr, bytes) in self.data.iter() {
            preemption_point();
            #[cfg(feature = "breenfs_corrupt_inject")]
            if let Some((injection, target)) = injection {
                let start = addr * (BLOCK_SIZE / sector) as u64;
                injection.write_selected(target, start, sector, bytes, &write_data, |flip| {
                    crate::serial_println!(
                        "\n[breenfs] corrupt-inject block={} offset={} bit={}",
                        flip.block, flip.offset, flip.bit
                    );
                })?;
                continue;
            }
            join.add(addr, bytes, |addr, bytes| stream.write(addr, bytes)).map_err(at(DataWrite))?;
        }
        join.end(|addr, bytes| stream.write(addr, bytes)).map_err(at(DataWrite))?;
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        drop(data_step);
        {
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            let _wait = crate::profile::Step::enter(crate::profile::CK_NODE_WAIT);
            cache.submit(device, group).wait().map_err(at(DataWrite))?;
        }
        // Each data chain, early or late, completes and is checked before
        // the FLUSH below is submitted (NOTES.md, ordering argument (a)).
        {
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            let _wait = crate::profile::Step::enter(crate::profile::CK_DATA_WAIT);
            stream.finish().map_err(at(DataWrite))?;
        }
        #[cfg(feature = "breenfs_commit_window")]
        if let Some(selected) = window {
            faults::Faults::window(selected, faults::Window::NodeWrites);
        }
        preemption_point();
        {
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            let _flush = crate::profile::Step::enter(crate::profile::CK_DATA_FLUSH);
            cache.flush(device).map_err(at(DataFlush))?;
        }
        #[cfg(feature = "breenfs_commit_window")]
        if let Some(selected) = window {
            faults::Faults::window(selected, faults::Window::FirstFlush);
        }
        preemption_point();
        let whole_slot = device.max_single_write_bytes() >= BLOCK_SIZE;
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let sb_step = crate::profile::Step::enter(crate::profile::CK_SB_WRITE);
        self.superblocks(|addr, bytes| {
            #[cfg(feature = "breenfs_commit_window")]
            if let Some(selected) = window {
                if addr == slot_block(self.sb.total_blocks, 1, self.sb.slot) {
                    faults::Faults::window(selected, faults::Window::BetweenRings);
                }
            }
            let start = addr * (BLOCK_SIZE / sector) as u64;
            if checkpoint {
                if whole_slot {
                    return superblock_request(cache, device, || cache.write_uncached(device, start, bytes))
                        .map_err(at(SuperblockWrite));
                }
                for (i, bytes) in bytes.chunks_exact(sector).enumerate() {
                    superblock_request(cache, device, || cache.write_uncached(device, start + i as u64, bytes))
                        .map_err(at(SuperblockWrite))?;
                }
                return Ok(());
            }
            if whole_slot {
                return superblock_request(cache, device, || cache.write_through_blocks(device, start, bytes))
                    .map_err(at(SuperblockWrite));
            }
            for (i, bytes) in bytes.chunks_exact(sector).enumerate() {
                preemption_point();
                superblock_request(cache, device,
                    || cache.write(device, WriteGroup::WriteThrough, start + i as u64, bytes))
                    .map_err(at(SuperblockWrite))?;
            }
            Ok(())
        })?;
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        drop(sb_step);
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let _flush = crate::profile::Step::enter(crate::profile::CK_SB_FLUSH);
        superblock_request(cache, device, || cache.flush(device)).map_err(at(SuperblockFlush))
    }
    fn superblocks<E>(
        &self,
        mut write: impl FnMut(u64, &[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        if self.formatting {
            for ring in 0..2 {
                preemption_point();
                for slot in 0..4 {
                    if slot != self.sb.slot {
                        write(
                            slot_block(self.sb.total_blocks, ring, slot),
                            &[0; BLOCK_SIZE],
                        )?;
                    }
                }
            }
        }
        let mut sb = self.sb.clone();
        for ring in 0..2 {
            preemption_point();
            sb.ring = ring;
            write(slot_block(sb.total_blocks, ring, sb.slot), &sb.encode())?;
        }
        Ok(())
    }
}

// Dependency order is children, FS roots, SPACE leaves, SPACE ancestors.
// `done` and `visiting` have room reserved for each node in `pending`.
fn fill(
    ptr: BlockPtr,
    pending: &mut OrderedMap<u64, Arc<btree::Node>>,
    done: &mut OrderedMap<u64, EncodedNode>,
    visiting: &mut OrderedSet<u64>,
    generation: u64,
    uuid: [u8; 16],
) -> Result<BlockPtr, Error> {
    let mut failed = None;
    let filled = fill_in(ptr, pending, done, visiting, generation, uuid, &mut failed);
    // `fill_in` stores its error in the slot before it returns early.
    filled.ok_or_else(|| failed.unwrap_or(Error::EIO))
}

/// `fill`'s recursion: one call per level of the SPACE tree and then of an
/// FS tree below a SPACE leaf's ROOT item, so up to sixteen frames, on the
/// boot stack during mount recovery's commits. This frame holds the node
/// and its loop, not an error value: a failure is stored once in the
/// caller's slot and the call returns early.
/// The node's own work runs out of line.
#[allow(clippy::too_many_arguments)]
fn fill_in(
    ptr: BlockPtr,
    pending: &mut OrderedMap<u64, Arc<btree::Node>>,
    done: &mut OrderedMap<u64, EncodedNode>,
    visiting: &mut OrderedSet<u64>,
    generation: u64,
    uuid: [u8; 16],
    failed: &mut Option<Error>,
) -> Option<BlockPtr> {
    preemption_point();
    let mut node = match fill_start(ptr, pending, done, visiting, generation, uuid, failed)? {
        FillStart::Filled(filled) => return Some(filled),
        FillStart::Node(node) => node,
    };
    let h = node.header;
    if h.level > 0 || h.tree == 2 {
        let Some(node) = Arc::get_mut(&mut node) else {
            *failed = Some(Error::EIO);
            return None;
        };
        if h.level > 0 {
            for entry in &mut node.children {
                let child = BlockPtr {
                    addr: entry.child_addr, generation: entry.child_generation,
                    csum: entry.child_csum, level: h.level - 1,
                };
                entry.child_csum = fill_in(child, pending, done, visiting, generation, uuid, failed)?.csum;
            }
        } else {
            for i in 0..node.items.len() {
                preemption_point();
                #[cfg(test)] btree::measurement::edit_cost(|c| c.slots += 1);
                let Some(root) = root_item(node, i, failed)? else { continue };
                let filled = fill_in(root, pending, done, visiting, generation, uuid, failed)?;
                set_root_item(node, i, filled, failed)?;
            }
        }
    }
    fill_finish(&node, h.addr, done, visiting, failed)
}

enum FillStart {
    /// The pointer to use: an encoded node's, or the pointer itself for a
    /// node not pending.
    Filled(BlockPtr),
    /// A pending node to fill, private when it has pointers to fill.
    Node(Arc<btree::Node>),
}

/// A node's lookup and checks before `fill_in` fills its pointers.
#[inline(never)]
fn fill_start(
    ptr: BlockPtr,
    pending: &mut OrderedMap<u64, Arc<btree::Node>>,
    done: &mut OrderedMap<u64, EncodedNode>,
    visiting: &mut OrderedSet<u64>,
    generation: u64,
    uuid: [u8; 16],
    failed: &mut Option<Error>,
) -> Option<FillStart> {
    let start = (|| -> Result<FillStart, Error> {
        if let Some(encoded) = done.get(&ptr.addr) {
            if ptr != (BlockPtr { csum: 0, ..encoded.ptr }) { return Err(Error::EIO); }
            return Ok(FillStart::Filled(encoded.ptr));
        }
        if !visiting.insert_reserved(ptr.addr) { return Err(Error::EIO); }
        let Some(mut node) = pending.remove(&ptr.addr) else {
            visiting.remove(&ptr.addr);
            return Ok(FillStart::Filled(ptr));
        };
        let h = node.header;
        if node.private_ptr() != ptr || h.generation != generation || h.fs_uuid != uuid
            || h.level >= 8 || !(1..=2).contains(&h.tree)
        {
            return Err(Error::EIO);
        }
        if (h.level > 0 || h.tree == 2) && Arc::get_mut(&mut node).is_none() {
            #[cfg(test)]
            btree::measurement::edit_cost(|c| {
                c.copies += 1;
                c.slots += (node.items.len() + node.children.len()) as u64;
            });
            // A shared node is copied before its pointers are filled, and
            // the copy is fallible (DEV-88(3)).
            node = Arc::try_new(node.try_clone()?).map_err(|_| Error::BlockRead(BlockError::OutOfMemory))?;
        }
        Ok(FillStart::Node(node))
    })();
    start.map_err(|error| *failed = Some(error)).ok()
}

/// The FS root pointer item `i` of a SPACE leaf holds, when it is a ROOT item.
#[inline(never)]
fn root_item(node: &btree::Node, i: usize, failed: &mut Option<Error>) -> Option<Option<BlockPtr>> {
    let (key, bytes) = &node.items[i];
    if key.item_type != format::ROOT {
        return Some(None);
    }
    Root::decode(bytes).map(|root| Some(root.root)).map_err(|error| *failed = Some(error.into())).ok()
}

/// Store the filled FS root pointer in ROOT item `i`.
#[inline(never)]
fn set_root_item(node: &mut btree::Node, i: usize, filled: BlockPtr, failed: &mut Option<Error>) -> Option<()> {
    let set = (|| -> Result<(), Error> {
        let (_, bytes) = &node.items[i];
        let mut root = Root::decode(bytes)?;
        root.root = filled;
        node.replace_payload(i, btree::Value::copy(&root.encode()?)?);
        Ok(())
    })();
    set.map_err(|error| *failed = Some(error)).ok()
}

/// Encode the filled node and record it as done.
#[inline(never)]
fn fill_finish(
    node: &btree::Node,
    addr: u64,
    done: &mut OrderedMap<u64, EncodedNode>,
    visiting: &mut OrderedSet<u64>,
    failed: &mut Option<Error>,
) -> Option<BlockPtr> {
    match node.encode() {
        Ok((filled, bytes)) => {
            done.insert_reserved(addr, EncodedNode::new(filled, bytes));
            visiting.remove(&addr);
            Some(filled)
        }
        Err(error) => {
            *failed = Some(error.into());
            None
        }
    }
}
/// A generation's private data runs by starting block, as `prepare` reads
/// them. The formatter reads back one run at a time; mounted writers borrow it.
pub trait DataRuns {
    fn run(&self, start: u64) -> Result<impl AsRef<[u8]>, Error>;
    fn count(&self) -> usize;
    /// Each run's start and length in bytes, in block order.
    fn runs(&self) -> impl Iterator<Item = (u64, usize)> + '_;
    fn pending_writes(&self) -> impl Iterator<Item = (u64, &[u8])> + '_;
}
impl DataRuns for BTreeMap<u64, Vec<u8>> {
    fn run(&self, start: u64) -> Result<impl AsRef<[u8]>, Error> { self.get(&start).map(Vec::as_slice).ok_or(Error::EIO) }
    fn count(&self) -> usize { self.len() }
    fn runs(&self) -> impl Iterator<Item = (u64, usize)> + '_ { self.iter().map(|(&start, bytes)| (start, bytes.len())) }
    fn pending_writes(&self) -> impl Iterator<Item = (u64, &[u8])> + '_ { self.iter().map(|(&start, bytes)| (start, bytes.as_slice())) }
}
impl<T: core::ops::Deref<Target = [u8]>> DataRuns for OrderedMap<u64, T> {
    fn run(&self, start: u64) -> Result<impl AsRef<[u8]>, Error> { self.get(&start).map(core::ops::Deref::deref).ok_or(Error::EIO) }
    fn count(&self) -> usize { self.len() }
    fn runs(&self) -> impl Iterator<Item = (u64, usize)> + '_ { self.iter().map(|(&start, bytes)| (start, bytes.len())) }
    fn pending_writes(&self) -> impl Iterator<Item = (u64, &[u8])> + '_ { self.iter().map(|(&start, bytes)| (start, &**bytes)) }
}

/// A transaction or SPACE failure during preparation: a refused allocation
/// stays one (`NodeRead` with cause Allocation), so the publication can keep
/// frozen N for a retry (DEV-88(3)); the rest are EIO.
fn txn_error(error: super::txn::Error) -> Error {
    match error {
        super::txn::Error::Tree(error) => Error::from(error),
        super::txn::Error::Space(error) => space_error(error),
        super::txn::Error::Invalid => Error::EIO,
    }
}
fn space_error(error: super::space::Error) -> Error {
    match error {
        super::space::Error::Tree(error) => Error::from(error),
        _ => Error::EIO,
    }
}

pub(crate) fn slot_block(total: u64, ring: u8, slot: u8) -> u64 {
    (if ring == 0 { 16 } else { total - 4 }) + u64::from(slot)
}
pub(crate) fn partition_blocks(device: &dyn BlockDevice) -> Result<u64, Error> {
    let sector = device.block_size();
    if sector == 0 || sector > BLOCK_SIZE || BLOCK_SIZE % sector != 0 {
        return Err(Error::EIO);
    }
    device
        .num_blocks()
        .checked_div((BLOCK_SIZE / sector) as u64)
        .filter(|n| *n >= 16384)
        .ok_or(Error::EIO)
}
pub(crate) fn read(device: &dyn BlockDevice, addr: u64, len: usize) -> Result<Vec<u8>, Error> {
    if len % BLOCK_SIZE != 0 {
        return Err(Error::EIO);
    }
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).map_err(|_| Error::BlockRead(BlockError::OutOfMemory))?;
    bytes.resize(len, 0);
    read_into(device, addr, &mut bytes)?;
    Ok(bytes)
}
/// Read whole blocks starting at block `addr` into `bytes`, in one device
/// request (E24 ledger 372, #3040).
pub(crate) fn read_into(device: &dyn BlockDevice, addr: u64, bytes: &mut [u8]) -> Result<(), Error> {
    let total = partition_blocks(device)?;
    let sector = device.block_size();
    let len = bytes.len();
    if len % BLOCK_SIZE != 0
        || addr
            .checked_add((len / BLOCK_SIZE) as u64)
            .is_none_or(|end| end > total)
    {
        return Err(Error::EIO);
    }
    let start = addr
        .checked_mul((BLOCK_SIZE / sector) as u64)
        .ok_or(Error::EIO)?;
    device
        .read_blocks(start, len / sector, bytes)
        .map_err(Error::BlockRead)
}
pub(crate) fn write(device: &dyn BlockDevice, addr: u64, bytes: &[u8]) -> Result<(), Error> {
    let total = partition_blocks(device)?;
    let sector = device.block_size();
    if bytes.len() % BLOCK_SIZE != 0
        || addr
            .checked_add((bytes.len() / BLOCK_SIZE) as u64)
            .is_none_or(|end| end > total)
    {
        return Err(Error::EIO);
    }
    let start = addr
        .checked_mul((BLOCK_SIZE / sector) as u64)
        .ok_or(Error::EIO)?;
    for (i, b) in bytes.chunks_exact(sector).enumerate() {
        device
            .write_block(start + i as u64, b)
            .map_err(|_| Error::EIO)?;
    }
    Ok(())
}
/// `write` as whole device requests of up to the device's single-write
/// limit each (the journal's entries, v2 design 3.2).
pub fn write_run(device: &dyn BlockDevice, addr: u64, bytes: &[u8]) -> Result<(), Error> {
    let total = partition_blocks(device)?;
    let sector = device.block_size();
    if bytes.len() % BLOCK_SIZE != 0
        || addr.checked_add((bytes.len() / BLOCK_SIZE) as u64).is_none_or(|end| end > total)
    {
        return Err(Error::EIO);
    }
    let start = addr.checked_mul((BLOCK_SIZE / sector) as u64).ok_or(Error::EIO)?;
    let chunk = (device.max_single_write_bytes() / BLOCK_SIZE * BLOCK_SIZE).max(BLOCK_SIZE);
    for (i, run) in bytes.chunks(chunk).enumerate() {
        let first = start + (i * chunk / sector) as u64;
        device.write_blocks(first, run.len() / sector, run).map_err(Error::BlockRead)?;
    }
    Ok(())
}
/// Read-only backing store for a transaction or recovery walk.
pub struct DeviceStore<'a>(pub &'a dyn BlockDevice);
impl DeviceStore<'_> {
    pub(crate) fn read_at(&self, addr: u64, len: usize) -> Result<Vec<u8>, btree::Error> {
        read(self.0, addr, len).map_err(|error| match error {
            Error::BlockRead(error) => btree::Error::Read(btree::ReadFailure { cause: error.into(), addr }),
            _ => btree::Error::Store,
        })
    }
}
impl NodeStore for DeviceStore<'_> {
    fn get(&self, addr: u64) -> Result<Vec<u8>, btree::Error> {
        self.read_at(addr, NODE_SIZE)
    }
    fn put(&mut self, _: u64, _: Vec<u8>) -> Result<(), btree::Error> {
        Err(btree::Error::Store)
    }
    fn alloc(&mut self) -> Result<u64, btree::Error> {
        Err(btree::Error::Store)
    }
}
