//! Platform shims for executing the production shm namespace/mapping code.
use crate::memory::{Addr, Flags, Frame, HostPage};
use std::{
    collections::BTreeMap,
    sync::{Mutex, MutexGuard},
};

pub mod process {
    pub use crate::capability;
    pub use crate::namespaces::{namespace, pid_ns, user_ns};
    pub const RESERVED_INIT_PID: u64 = 1;
    use super::*;
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    pub struct ProcessId(u64);
    impl ProcessId {
        pub const fn new(v: u64) -> Self {
            Self(v)
        }
        pub fn as_u64(self) -> u64 {
            self.0
        }
    }
    #[derive(Default)]
    pub struct MemoryLocks {
        pub future: bool,
        pub onfault: bool,
        pub ranges: Vec<(u64, u64)>,
    }
    impl MemoryLocks {
        pub fn additional(&self, start: u64, end: u64) -> u64 {
            end - start
        }
        pub fn reserve_split(&mut self) -> Result<(), u64> {
            self.ranges.try_reserve(2).map_err(|_| 12)
        }
        pub fn insert_reserved(&mut self, start: u64, end: u64) -> Result<(), u64> {
            self.ranges.push((start, end));
            Ok(())
        }
    }
    pub mod limits {
        /// The fixture sets no resource limits; `check_limit` is stubbed.
        pub struct Limits;
        pub const MEMLOCK: usize = 8;
        pub const INFINITY: u64 = u64::MAX;
        pub struct Rlimit {
            pub soft: u64,
        }
        impl Limits {
            pub fn get(&self, _resource: usize) -> Rlimit {
                Rlimit { soft: INFINITY }
            }
        }
    }
    pub struct Signals;
    impl Signals {
        pub fn raise_unavoidable(&mut self, _s: u32, _i: crate::signal::types::SigInfo) {}
    }
    pub struct Process {
        pub id: ProcessId,
        pub signals: Signals,
        pub address_space: Option<std::sync::Arc<super::address_space::AddressSpace>>,
        pub fd_table: crate::ipc::fd::FdTable,
        pub limits: limits::Limits,
    }
    impl Process {
        pub fn new(id: u64) -> Self {
            Self {
                id: ProcessId(id),
                signals: Signals,
                address_space: Some(std::sync::Arc::new(super::address_space::AddressSpace::new())),
                fd_table: crate::ipc::fd::FdTable::default(),
                limits: limits::Limits,
            }
        }

        /// The row's address space, as the tests read it.
        pub fn space(&self) -> &super::address_space::AddressSpace {
            self.address_space.as_deref().expect("row has an address space")
        }
    }
    #[derive(Default)]
    pub struct ProcessManager {
        pub rows: BTreeMap<u64, Process>,
    }
    impl ProcessManager {
        pub fn get_process_mut(&mut self, pid: ProcessId) -> Option<&mut Process> {
            self.rows.get_mut(&pid.as_u64())
        }
        pub fn find_address_space_by_thread_mut(
            &mut self,
            tid: u64,
        ) -> Option<(ProcessId, &mut Process)> {
            self.find_process_by_thread_mut(tid)
        }
        pub fn find_process_by_thread_mut(
            &mut self,
            tid: u64,
        ) -> Option<(ProcessId, &mut Process)> {
            self.rows.get_mut(&tid).map(|p| (p.id, p))
        }
        pub fn find_process_by_thread(&self, tid: u64) -> Option<(ProcessId, &Process)> {
            self.rows.get(&tid).map(|p| (p.id, p))
        }
        pub fn iter_processes_mut(&mut self) -> impl Iterator<Item = (ProcessId, &mut Process)> {
            self.rows.values_mut().map(|p| (p.id, p))
        }
        pub fn iter_processes(&self) -> impl Iterator<Item = (ProcessId, &Process)> {
            self.rows.values().map(|p| (p.id, p))
        }
    }
    static MANAGER: Mutex<Option<ProcessManager>> = Mutex::new(None);
    pub fn manager() -> MutexGuard<'static, Option<ProcessManager>> {
        MANAGER.lock().unwrap()
    }
    pub fn with_process_manager<R>(f: impl FnOnce(&mut ProcessManager) -> R) -> Option<R> {
        manager().as_mut().map(f)
    }
    pub fn process_manager_held_on_current_cpu() -> bool {
        false
    }
    pub fn manager_for_address_space(_tid: u64) -> MutexGuard<'static, Option<ProcessManager>> {
        manager()
    }
}

/// The address space a row runs on (`memory/address_space.rs`, E2.8): the
/// mapping lock over the VMAs and placement state, and the page-table lock
/// over the table and memory locks, with the production field names.
pub mod address_space {
    use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

    thread_local! {
        /// What another process does before the next call for this row's space.
        pub static BEFORE_CURRENT: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
        /// This row's READ_IMPLIES_EXEC.
        pub static READS_EXECUTE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    thread_local! {
        /// The number of a space, and what another process does before that is read next.
        pub static BEFORE_READ: std::cell::RefCell<Option<(u64, Box<dyn FnOnce()>)>> = const { std::cell::RefCell::new(None) };
    }

    pub fn read_implies_exec() -> bool {
        READS_EXECUTE.get()
    }

    pub struct Mapping {
        pub vmas: Vec<crate::memory::vma::Vma>,
        pub mmap_hint: u64,
        pub limits: Arc<crate::process::limits::Limits>,
    }
    impl Mapping {
        pub fn caller_limits(&self) -> &crate::process::limits::Limits {
            &self.limits
        }

        pub(crate) fn vma_at(&self, address: u64) -> Option<&crate::memory::vma::Vma> {
            self.vmas.iter().find(|vma| vma.start.as_u64() <= address && address < vma.end.as_u64())
        }

        pub(crate) fn overlapping_vma(&self, start: u64, end: u64) -> Option<&crate::memory::vma::Vma> {
            self.vmas.iter().find(|vma| vma.start.as_u64() < end && start < vma.end.as_u64())
        }

        pub(crate) fn push_vma(&mut self, vma: crate::memory::vma::Vma) {
            self.vmas.push(vma);
        }
    }
    pub struct Tables {
        pub table: Option<Box<super::ProcessPageTable>>,
        pub memory_locks: crate::process::MemoryLocks,
    }
    pub struct AddressSpace {
        id: u64,
        mapping: RwLock<Mapping>,
        tables: Mutex<Tables>,
        changes: crate::sync::Progress,
    }
    /// What a fault's lookup found, as `address_space_core` has it.
    #[derive(Debug, PartialEq, Eq)]
    pub enum Lookup<W> {
        Unhandled,
        Resolved,
        Signal(u32),
        NoMemory,
        Wait(W, u64),
        WaitMapping,
        Again,
    }
    pub type MappingRead<'a> = RwLockReadGuard<'a, Mapping>;
    pub type MappingWrite<'a> = RwLockWriteGuard<'a, Mapping>;
    pub type TablesGuard<'a> = MutexGuard<'a, Tables>;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    pub fn last_address_space() -> u64 {
        NEXT.load(std::sync::atomic::Ordering::Relaxed) - 1
    }
    impl AddressSpace {
        /// Numbered as the kernel's are: upward, and none used twice.
        pub fn new() -> Self {
            Self {
                id: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                mapping: RwLock::new(Mapping {
                    vmas: Vec::new(),
                    mmap_hint: crate::memory::layout::MMAP_REGION_END,
                    limits: Arc::new(crate::process::limits::Limits),
                }),
                tables: Mutex::new(Tables {
                    table: Some(Box::default()),
                    memory_locks: crate::process::MemoryLocks::default(),
                }),
                changes: crate::sync::Progress::new(),
            }
        }
        pub fn id(&self) -> u64 {
            self.id
        }
        pub fn mapping_progress(&self) -> &crate::sync::Progress {
            &self.changes
        }
        pub fn read(&self) -> MappingRead<'_> {
            // What another process does before this space is read for the first time.
            if BEFORE_READ.with_borrow(|next| next.as_ref().is_some_and(|&(id, _)| id == self.id)) {
                BEFORE_READ.take().expect("just seen").1();
            }
            self.mapping.read().unwrap()
        }
        pub fn write(&self) -> MappingWrite<'_> {
            self.mapping.write().unwrap()
        }
        pub fn tables(&self) -> TablesGuard<'_> {
            self.tables.lock().unwrap()
        }
        /// The mapping lock exclusive, then the page-table lock.
        pub fn change_current(&self) -> SpaceMut<'_> {
            let mapping = self.write();
            let tables = self.tables();
            SpaceMut { tables, mapping, privileged: false }
        }
    }
    pub struct SpaceMut<'a> {
        pub tables: TablesGuard<'a>,
        pub mapping: MappingWrite<'a>,
        pub privileged: bool,
    }
    impl SpaceMut<'_> {
        pub(crate) fn push_vma(&mut self, vma: crate::memory::vma::Vma) {
            self.mapping.push_vma(vma);
        }
    }
    /// The space of the current thread's row, read with PROCESS_MANAGER
    /// released again before the caller locks the space.
    pub fn current() -> Option<Arc<AddressSpace>> {
        if let Some(other) = BEFORE_CURRENT.take() {
            other();
        }
        let row = crate::CURRENT.with(|c| c.get());
        crate::process::manager().as_ref()?.rows.get(&row)?.address_space.clone()
    }
}

#[derive(Default)]
pub struct ProcessPageTable {
    pub pages: BTreeMap<u64, (Frame, Flags)>,
}
impl ProcessPageTable {
    pub fn translate(&self, addr: Addr) -> Option<Frame> {
        self.pages.get(&(addr.as_u64() & !4095)).map(|p| p.0)
    }
    pub fn get_page_info(&self, page: HostPage) -> Option<(Frame, Flags)> {
        self.pages.get(&page.start_address().as_u64()).copied()
    }
    /// No fork copies this table, so the read under the mapping lock is the
    /// same lookup.
    pub fn leaf_under_mapping_lock(&self, page: HostPage) -> Option<(Frame, Flags)> {
        self.get_page_info(page)
    }
    pub fn map_page(
        &mut self,
        page: HostPage,
        frame: Frame,
        flags: Flags,
    ) -> Result<(), &'static str> {
        if self.pages.contains_key(&page.start_address().as_u64()) {
            return Err("duplicate");
        }
        crate::memory::frame_metadata::frame_incref(frame);
        self.pages
            .insert(page.start_address().as_u64(), (frame, flags));
        Ok(())
    }
    pub fn next_mapped_page(&self, from: u64, to: u64) -> Option<HostPage> {
        if from >= to {
            return None;
        }
        self.pages
            .range(from..to)
            .next()
            .map(|(a, _)| HostPage::containing_address(Addr::new(*a)))
    }
    pub fn unmap_page_deferred(&mut self, page: HostPage) -> Result<ReleasedLeaf, &'static str> {
        if crate::REFUSE_UNMAP.get() {
            return Err("no custody record");
        }
        self.pages
            .remove(&page.start_address().as_u64())
            .map(|p| ReleasedLeaf(p.0))
            .ok_or("absent")
    }
    pub fn update_page_flags(&mut self, page: HostPage, flags: Flags) -> Result<(), &'static str> {
        let entry = self
            .pages
            .get_mut(&page.start_address().as_u64())
            .ok_or("absent")?;
        entry.1 = flags;
        Ok(())
    }
    pub fn resolve_cow_write(&mut self, addr: u64, _pid: u64) -> bool {
        if crate::FAIL_COW_ALLOC.with(|f| f.replace(false)) {
            return false;
        }
        let page = addr & !4095;
        let Some((old, flags)) = self.pages.get(&page).copied() else {
            return false;
        };
        if !crate::memory::process_memory::is_cow_page(flags) {
            return false;
        }
        let new = crate::memory::frame_allocator::allocate_frame();
        unsafe {
            std::ptr::copy_nonoverlapping(
                old.start_address().as_u64() as *const u8,
                new.start_address().as_u64() as *mut u8,
                4096,
            );
        }
        crate::memory::frame_metadata::frame_register(new);
        let mut flags = flags;
        flags.remove(Flags::BIT_9);
        flags.insert(Flags::WRITABLE);
        self.pages.insert(page, (new, flags));
        crate::object::release_frame(old);
        true
    }
}
impl Drop for ProcessPageTable {
    fn drop(&mut self) {
        for (_, (frame, _)) in std::mem::take(&mut self.pages) {
            crate::object::release_frame(frame);
        }
    }
}
pub struct ReleasedLeaf(Frame);
impl ReleasedLeaf {
    pub fn flush(self) -> Self {
        self
    }
    pub fn release(self) {
        crate::object::release_frame(self.0);
    }
}

pub mod fd {
    use crate::{fs::vfs::mount_table::MountHold, ipc::object::IpcFile};
    use std::{collections::BTreeMap, sync::Arc};
    #[derive(Clone, Debug)]
    pub enum FdKind {
        Ipc(Arc<dyn IpcFile>),
        Other,
    }
    pub struct FileDescriptor {
        pub kind: FdKind,
        flags: u32,
        pub mount: Option<MountHold>,
    }
    impl FileDescriptor {
        pub fn try_opened(kind: FdKind, flags: u32) -> Result<Self, u64> {
            Ok(Self { kind, flags, mount: None })
        }
        pub fn on_mount(self, mount: Option<MountHold>) -> Self {
            Self { mount, ..self }
        }
        pub fn readable(&self) -> bool {
            self.flags & 3 != 1
        }
        pub fn writable(&self) -> bool {
            self.flags & 3 != 0
        }
    }
    #[derive(Default)]
    pub struct FdTable {
        entries: BTreeMap<i32, FileDescriptor>,
        next: i32,
        reserved: Vec<i32>,
        /// Stands for the kernel's `ThreadSignals::exec_victim` on the
        /// installing thread: `install_held` is refused, and gives the slot
        /// back itself, as `ipc/fd.rs` does (`refuse_marked_installer`).
        pub refuse_marked: bool,
        /// The number a CLONE_FILES sharer reserved after a refused install
        /// gave it back, before the installer's next PROCESS_MANAGER hold.
        pub sharer_slot: Option<i32>,
    }
    impl FdTable {
        pub fn try_reserve_slot(&mut self) -> Result<i32, i32> {
            self.next += 1;
            self.reserved.push(self.next);
            Ok(self.next)
        }
        pub fn install_held(&mut self, fd: i32, desc: FileDescriptor) -> Result<i32, FileDescriptor> {
            if self.refuse_marked {
                self.release_reserved(fd);
                self.reserved.push(fd);
                self.sharer_slot = Some(fd);
                return Err(desc);
            }
            self.release_reserved(fd);
            self.entries.insert(fd, desc);
            Ok(fd)
        }
        pub fn release_reserved(&mut self, fd: i32) {
            self.reserved.retain(|&slot| slot != fd);
        }
        pub fn is_reserved(&self, fd: i32) -> bool {
            self.reserved.contains(&fd)
        }
        pub fn get(&self, fd: i32) -> Option<&FileDescriptor> {
            self.entries.get(&fd)
        }
    }
}
