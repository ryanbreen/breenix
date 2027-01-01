//! Run the production shared-object and VMA logic with a host frame allocator.
#![cfg(test)]
#![feature(allocator_api)]

#[path = "../../test-support/fail_alloc.rs"]
mod fail_alloc;
#[path = "../../test-support/masked.rs"]
mod masked;
#[path = "../../test-support/progress.rs"]
mod progress;
extern crate alloc;
use attributes::AttributeChange::{Mode, Owner};
use attrs::{Kgid, Kuid};
pub use fs::vfs::{SetAttr, Timestamp};

#[allow(dead_code)]
#[path = "../../../kernel/src/process/capability.rs"]
pub mod capability;
#[path = "../../../kernel/src/fs/attrs.rs"]
pub mod attrs;

pub mod irq_safe_mutex {
    pub use crate::masked::IrqSpinLock as IrqSafeMutex;
}
pub mod sync {
    pub use crate::masked::{IrqSpinLock as SpinLock, SleepGuard, SleepLock};
    pub use crate::progress::{Progress, ProgressEnd};
}
pub mod window {
    pub mod readers {
        // These IPC fixtures exercise ordinary shared mappings only.
        #[derive(Debug)]
        pub enum Reader {}
        impl Reader {
            /// No compositor claim exists here, so no mapping depends on one.
            pub fn ended(&self) -> bool {
                match *self {}
            }
        }
    }
}
#[path = "../../test-support/notify.rs"]
pub mod notify;
#[path = "../../../kernel/src/fs/errno.rs"]
pub mod fs_errno;
#[path = "../../../kernel/src/fs/vfs/held_names.rs"]
#[allow(dead_code)]
pub mod held_names;
pub mod names {
    pub const PATH_MAX: usize = 4096;
}
#[path = "../../test-support/sleep_mutex.rs"]
pub mod sleep_mutex;
#[path = "../../../kernel/src/fs/vfs/attributes.rs"]
pub mod attributes;
#[path = "../../test-support/namespaces.rs"]
pub mod namespaces;
pub mod fs {
    pub use crate::{attrs, fs_errno as errno, notify};
    pub mod vfs {
        pub use crate::attributes;
        #[derive(Default)]
        pub struct SetAttr {
            pub expected: Option<crate::attrs::InodeAttrs>,
            pub mode: Option<u16>,
            pub uid: Option<crate::attrs::Kuid>,
            pub gid: Option<crate::attrs::Kgid>,
            pub atime: Option<Timestamp>,
            pub mtime: Option<Timestamp>,
        }
        pub struct VNode {
            pub map: crate::memory::file_map::MapState,
        }
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub struct Timestamp {
            pub sec: i64,
            pub nsec: u32,
        }
        /// fallocate(2)'s modes.
        pub mod falloc {
            pub const KEEP_SIZE: u32 = 1;
            pub const ZERO_RANGE: u32 = 0x10;
        }
        pub mod mount_table {
            /// A hold on a mount, by its number.
            #[derive(Debug, PartialEq)]
            pub struct MountHold(pub usize);
            impl MountHold {
                pub fn again(&self) -> Self {
                    Self(self.0)
                }
            }
        }
        pub use crate::held_names;
        /// The production `vfs::dense_region`: a file with no holes is data up
        /// to its size (lseek(2) SEEK_DATA and SEEK_HOLE).
        pub fn dense_region(size: u64, start: u64, data: bool) -> Result<u64, u64> {
            if start >= size {
                return Err(crate::syscall::errno::ENXIO as u64);
            }
            Ok(if data { start } else { size })
        }
        pub mod mount {
            pub fn find_mount(path: &str) -> Option<usize> {
                assert_eq!(path, "/dev");
                Some(1)
            }
            pub fn device_id(mount: usize) -> Option<u64> {
                assert_eq!(mount, 1);
                Some(1)
            }
        }
    }
    pub mod permissions {
        use crate::attrs::{Kgid, Kuid};
        #[derive(Clone)]
        pub struct Credentials {
            pub euid: Kuid,
            pub egid: Kgid,
            pub groups: Vec<Kgid>,
            pub umask: u32,
            pub user_ns: crate::process::user_ns::UserNs,
        }
        thread_local! { pub static CRED: std::cell::RefCell<Credentials> = std::cell::RefCell::new(Credentials { euid: Kuid::ROOT, egid: Kgid::ROOT, groups: vec![], umask: 0, user_ns: crate::process::user_ns::UserNs::FIRST }); }
        impl Credentials {
            pub fn current(_real: bool) -> Result<Self, u64> {
                Ok(CRED.with(|c| c.borrow().clone()))
            }
            pub fn may(&self, attrs: crate::attrs::InodeAttrs, wanted: u32) -> bool {
                if self.euid == Kuid::ROOT && attrs.is_dir() {
                    return true;
                }
                self.permits_mode(attrs.uid, attrs.gid, attrs.mode, wanted)
            }
            pub fn permits_mode(&self, uid: Kuid, gid: Kgid, mode: u32, wanted: u32) -> bool {
                if self.euid == Kuid::ROOT {
                    return wanted & 1 == 0 || mode & 0o111 != 0;
                }
                let shift = if self.euid == uid {
                    6
                } else if self.in_group(gid) {
                    3
                } else {
                    0
                };
                (mode >> shift) & wanted == wanted
            }
            pub fn owns(&self, attrs: crate::attrs::InodeAttrs) -> bool {
                self.euid == attrs.uid || self.has_over(crate::capability::FOWNER, attrs)
            }
            pub fn has_over(&self, _capability: u32, _: crate::attrs::InodeAttrs) -> bool {
                self.euid == Kuid::ROOT
            }
            pub fn keeps_set_group(&self, attrs: crate::attrs::InodeAttrs) -> bool {
                self.in_group(attrs.gid) || self.has_over(crate::capability::FSETID, attrs)
            }
            pub fn may_acl(&self, attrs: crate::attrs::InodeAttrs, _: Option<&crate::attrs::posix_acl::Acl>, wanted: u32) -> bool {
                self.may(attrs, wanted)
            }
            /// User 0 of this fixture has each capability.
            pub fn has(&self, _capability: u32, _: crate::process::user_ns::Over<'_>) -> bool {
                self.euid == Kuid::ROOT
            }
            pub fn in_group(&self, gid: Kgid) -> bool {
                self.egid == gid || self.groups.contains(&gid)
            }
        }
    }
    pub mod procfs {
        pub mod sysfs {
            /// `procfs/sysfs.rs` huge_page_refusal over the real layout.
            pub fn huge_page_refusal(cred: &crate::fs::permissions::Credentials) -> u64 {
                use crate::sysfs_layout as layout;
                layout::huge_page_refusal(cred.has(crate::capability::IPC_LOCK, crate::process::user_ns::Over::First), cred.in_group(crate::attrs::Kgid::stored(layout::HUGETLB_SHM_GROUP)))
            }
        }
    }
}
#[allow(dead_code)] // The layout uses only `render`.
#[path = "../../../kernel/src/fs/procfs/text.rs"]
mod text;
#[allow(dead_code)] // shm.rs uses only the huge-page decision.
#[path = "../../../kernel/src/fs/procfs/sysfs_layout.rs"]
mod sysfs_layout;
pub use masked::without_interrupts as arch_without_interrupts;
pub mod time {
    pub fn get_monotonic_time_ns() -> (u64, u64) {
        (0, 0)
    }
    pub fn get_real_time_ns() -> (i64, i64) {
        (current_unix_time_coarse(), 0)
    }
    pub fn current_unix_time_coarse() -> i64 {
        crate::ACTIVITY_TIME.with(|t| t.get())
    }
}
pub mod per_cpu_aarch64 {
    pub fn current_thread_ptr() -> *mut u8 {
        crate::ACTIVITY_THREAD.with(|t| t.as_ptr() as *mut u8)
    }
}
#[cfg(target_arch = "x86_64")]
pub mod arch_impl {
    pub trait PerCpuOps {
        fn current_thread_ptr() -> *mut u8;
    }
    pub mod x86_64 {
        pub mod percpu {
            pub struct X86PerCpu;
            impl crate::arch_impl::PerCpuOps for X86PerCpu {
                fn current_thread_ptr() -> *mut u8 {
                    crate::per_cpu_aarch64::current_thread_ptr()
                }
            }
        }
    }
}
thread_local! {
    static ACTIVITY_TIME:std::cell::Cell<i64>=const{std::cell::Cell::new(100)};
    static ACTIVITY_THREAD:std::cell::RefCell<task::thread::Thread>=const{std::cell::RefCell::new(task::thread::Thread{cpu_account:Some(task::thread::CpuAccount{process_id:77})})};
}
pub mod task {
    pub mod park {
        pub use crate::progress::{goes_round as retry_pause, PARKED};
    }
    pub mod waitqueue {
        pub struct WaitQueue;
    }
    pub mod thread {
        pub struct CpuAccount {
            pub process_id: u64,
        }
        pub struct Thread {
            pub cpu_account: Option<CpuAccount>,
        }
    }
    pub mod scheduler {
        pub const MAX_CPUS: usize = 4;
        pub fn set_resched_wanted() {}
        pub fn current_thread_id() -> Option<u64> {
            Some(crate::CURRENT.with(|c| c.get()))
        }
        pub fn current_cpu() -> usize {
            0
        }
        pub use crate::progress::goes_round as yield_current;
    }
}
pub mod syscall {
    pub mod nr {}
    /// Nothing kills the caller here.
    pub fn fatal_signal_pending() -> bool {
        false
    }
    pub mod errno {
        pub const EAGAIN: i32 = 11;
        pub const EIO: i32 = 5;
        pub const EOVERFLOW: i32 = 75;
        pub const EMLINK: i32 = 31;
        pub const EXDEV: i32 = 18;
        pub const EBUSY: i32 = 16;
        pub const EBADF: i32 = 9;
        pub const EPERM: i32 = 1;
        pub const EINVAL: i32 = 22;
        pub const ENOMEM: i32 = 12;
        pub const EFBIG: i32 = 27;
        pub const ENOSPC: i32 = 28;
        pub const ESRCH: i32 = 3;
        pub const EMFILE: i32 = 24;
        pub const EEXIST: i32 = 17;
        pub const EACCES: i32 = 13;
        pub const ENOENT: i32 = 2;
        pub const EISDIR: i32 = 21;
        pub const ENOTDIR: i32 = 20;
        pub const EFAULT: i32 = 14;
        pub const ENAMETOOLONG: i32 = 36;
        pub const EOPNOTSUPP: i32 = 95;
        pub const ENODEV: i32 = 19;
        pub const ENXIO: i32 = 6;
        pub const ETXTBSY: i32 = 26;
        pub const EINTR: i32 = 4;
        pub const E2BIG: i32 = 7;
        pub const ERANGE: i32 = 34;
        pub const EIDRM: i32 = 43;
    }
    #[derive(Debug, PartialEq, Eq)]
    pub enum SyscallResult {
        Ok(u64),
        Err(u64),
    }
    pub mod resource {
        pub fn write_length(offset: u64, length: usize, limit: u64) -> Result<usize, u64> {
            if length != 0 && offset >= limit {
                return Err(super::errno::EFBIG as u64);
            }
            Ok((length as u64).min(limit.saturating_sub(offset)) as usize)
        }
        pub fn current_fsize() -> u64 {
            crate::FSIZE_LIMIT.with(|f| f.get())
        }
        pub fn signal_fsize() {
            crate::FSIZE_SIGNAL.with(|f| f.set(true));
        }
    }
    pub mod userptr {
        pub fn copy_to_user<T: Copy>(ptr: *mut T, value: &T) -> Result<(), u64> {
            if ptr.is_null() {
                return Err(14);
            }
            unsafe {
                ptr.write(*value);
            }
            Ok(())
        }
        pub fn read_user_bytes(dst: *mut u8, src: u64, len: usize) -> Result<(), u64> {
            if src == 0 {
                return Err(14);
            }
            unsafe {
                std::ptr::copy_nonoverlapping(src as *const u8, dst, len);
            }
            Ok(())
        }
        thread_local! {
            /// What happens while the next write to a program's memory faults and sleeps.
            pub static BEFORE_WRITE: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
        }
        pub fn write_user_bytes(ptr: u64, bytes: *const u8, len: usize) -> Result<(), u64> {
            if let Some(other) = BEFORE_WRITE.take() {
                other();
            }
            if ptr == 0 {
                return Err(14);
            }
            unsafe {
                std::ptr::copy_nonoverlapping(bytes, ptr as *mut u8, len);
            }
            Ok(())
        }
    }
    pub mod fs {
        #[cfg(target_arch = "x86_64")]
        pub const O_DIRECTORY: u32 = 0x10000;
        #[cfg(target_arch = "aarch64")]
        pub const O_DIRECTORY: u32 = 0x4000;
        /// open(2) and lseek(2), as `syscall/fs.rs` defines them.
        pub const O_NOATIME: u32 = 0x40000;
        pub const SEEK_DATA: i32 = 3;
        pub const SEEK_HOLE: i32 = 4;
        #[derive(Clone, Copy)]
        pub struct Stat {
            pub st_dev: u64,
            pub st_ino: u64,
            pub st_mode: u32,
            pub st_nlink: u64,
            pub st_uid: crate::attrs::Kuid,
            pub st_gid: crate::attrs::Kgid,
            pub st_size: i64,
            pub st_blksize: i64,
            pub st_blocks: i64,
            pub st_atime: i64,
            pub st_atime_nsec: i64,
            pub st_mtime: i64,
            pub st_mtime_nsec: i64,
            pub st_ctime: i64,
            pub st_ctime_nsec: i64,
        }
        impl Stat {
            pub fn zeroed() -> Self {
                use crate::attrs::{Kgid, Kuid};
                Self {
                    st_dev: 0, st_ino: 0, st_mode: 0, st_nlink: 0, st_uid: Kuid::ROOT, st_gid: Kgid::ROOT,
                    st_size: 0, st_blksize: 0, st_blocks: 0, st_atime: 0, st_atime_nsec: 0, st_mtime: 0,
                    st_mtime_nsec: 0, st_ctime: 0, st_ctime_nsec: 0,
                }
            }
        }
    }
    pub mod mmap {
        /// Remove `space`'s VMAs in `[start, end)`, or refuse with ENOMEM,
        /// before removing any, the call `REFUSE_MUNMAP` names.
        pub fn unmap_range(
            space: &mut crate::memory::address_space::SpaceMut<'_>,
            start: u64,
            end: u64,
            _: EmptyTables,
        ) -> Result<(), u64> {
            let refused = crate::REFUSE_MUNMAP.with(|r| match r.get() {
                Some(0) => {
                    r.set(None);
                    true
                }
                Some(n) => {
                    r.set(Some(n - 1));
                    false
                }
                None => false,
            });
            if refused {
                return Err(12);
            }
            space.mapping.vmas.retain(|v| v.end.as_u64() <= start || v.start.as_u64() >= end);
            Ok(())
        }
        #[derive(Clone, Copy, PartialEq, Eq)]
        pub enum EmptyTables {
            Reclaim,
        }
        /// The kernel's rule for a hint, over the fixture's VMAs.
        pub fn free_hint(
            space: &crate::memory::address_space::SpaceMut<'_>,
            addr: u64,
            len: u64,
        ) -> Option<u64> {
            use crate::memory::layout::{MMAP_REGION_END, MMAP_REGION_START};
            let start = addr & !4095;
            let end = start.checked_add(len)?;
            (start >= MMAP_REGION_START
                && end <= MMAP_REGION_END
                && space.mapping.overlapping_vma(start, end).is_none())
            .then_some(start)
        }
        pub fn clear_for_mapping(
            p: &mut crate::memory::address_space::SpaceMut<'_>,
            start: u64,
            end: u64,
            _prot: crate::memory::vma::Protection,
            flags: crate::memory::vma::MmapFlags,
            _tables: EmptyTables,
        ) -> Result<(), u64> {
            use crate::memory::vma::MmapFlags;
            let overlaps = p
                .mapping
                .vmas
                .iter()
                .any(|v| v.start.as_u64() < end && start < v.end.as_u64());
            if overlaps && flags.contains(MmapFlags::FIXED_NOREPLACE) {
                return Err(17);
            }
            if overlaps && !flags.contains(MmapFlags::FIXED) {
                return Err(12);
            }
            if overlaps {
                p.mapping
                    .vmas
                    .retain(|v| v.end.as_u64() <= start || v.start.as_u64() >= end);
            }
            p.mapping.vmas.try_reserve(3).map_err(|_| 12u64)?;
            Ok(())
        }
    }
    pub mod memory_advice {
        pub fn sys_mlock(addr: u64, len: u64) -> super::SyscallResult {
            match populate(addr, addr + len) {
                Ok(()) => super::SyscallResult::Ok(0),
                Err(e) => super::SyscallResult::Err(e),
            }
        }
        pub fn record_mapping(
            _tables: &mut crate::memory::address_space::Tables,
            flags: crate::memory::vma::MmapFlags,
            _start: u64,
            _end: u64,
        ) -> bool {
            flags.contains(crate::memory::vma::MmapFlags::LOCKED)
        }
        pub fn check_limit(
            _privileged: bool,
            _limits: &crate::process::limits::Limits,
            _locks: &crate::process::MemoryLocks,
            _bytes: u64,
        ) -> Result<(), u64> {
            Ok(())
        }
        /// Production's shared-memory steps: prepare outside the mapping
        /// lock, then populate under it.
        pub fn populate(start: u64, end: u64) -> Result<(), u64> {
            for a in (start..end).step_by(4096) {
                crate::object::prepare_population(a)?;
                let space = crate::memory::address_space::current().ok_or(3u64)?;
                let populated = crate::object::populate_page(&mut space.change_current(), a);
                if populated != Some(Ok(true)) {
                    return Err(12);
                }
            }
            Ok(())
        }
    }
    pub mod memory_common {
        pub const PAGE_SIZE: u64 = 4096;
        pub fn get_current_thread_id() -> Option<u64> {
            Some(crate::CURRENT.with(|c| c.get()))
        }
        pub fn is_page_aligned(a: u64) -> bool {
            a & 4095 == 0
        }
        pub fn round_down_to_page(a: u64) -> u64 {
            a & !4095
        }
        pub fn flush_new_mapping(_a: crate::memory::Addr) {}
        pub fn flush_tlb(_a: crate::memory::Addr) {}
        pub fn release_placement(
            _p: &mut crate::memory::address_space::SpaceMut<'_>,
            _start: u64,
            _end: u64,
        ) {
        }
        pub fn place_below_hint(
            space: &mut crate::memory::address_space::SpaceMut<'_>,
            len: u64,
        ) -> Option<u64> {
            let p = &mut *space.mapping;
            let mut top = p.mmap_hint;
            loop {
                let start = top.checked_sub(len)? & !4095;
                if start < crate::memory::layout::MMAP_REGION_START {
                    return None;
                }
                if let Some(low) = p
                    .vmas
                    .iter()
                    .filter(|v| v.start.as_u64() < start + len && start < v.end.as_u64())
                    .map(|v| v.start.as_u64())
                    .min()
                {
                    top = low;
                } else {
                    p.mmap_hint = start;
                    return Some(start);
                }
            }
        }
        pub fn allocate_zeroed_frames(count: usize) -> Option<Vec<crate::memory::Frame>> {
            if crate::FAIL_PAGE.with(|f| f.replace(false)) {
                return None;
            }
            if let Some(frames) = crate::PREPARED_FRAMES.take() {
                assert_eq!(frames.len(), count);
                return Some(frames);
            }
            Some(
                (0..count)
                    .map(|_| crate::memory::frame_allocator::allocate_frame())
                    .collect(),
            )
        }
    }
}
pub mod signal {
    pub mod types {
        pub struct SigInfo;
        impl SigInfo {
            pub fn kernel() -> Self {
                Self
            }
        }
    }
    pub mod constants {
        pub const SIGBUS: u32 = 7;
        pub const SIGSEGV: u32 = 11;
        pub const SIGKILL: u32 = 9;
    }
}
#[path = "../../../kernel/src/memory/fork_copy.rs"]
pub mod host_fork_copy;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/space_walk.rs"]
pub mod host_space_walk;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/fault_wait.rs"]
pub mod host_fault_wait;
#[path = "../../../kernel/src/memory/vma.rs"]
pub mod host_vma;
#[path = "../../../kernel/src/memory/fault_ahead.rs"]
pub mod fault_ahead;
pub use memory::file_map;
pub mod memory {
    pub mod kmem {
        pub fn note_fault_out_of_memory() {}
    }
    pub use crate::{host_fault_wait as fault_wait, host_fork_copy as fork_copy, host_space_walk as space_walk};
    pub use crate::kernel_support::address_space;
    #[cfg(target_arch = "aarch64")]
    pub use arch_stub::{Page, PageTableFlags as Flags, Size4KiB, VirtAddr as Addr};
    #[cfg(target_arch = "x86_64")]
    pub use x86_64::{
        structures::paging::{Page, PageTableFlags as Flags, Size4KiB},
        VirtAddr as Addr,
    };
    pub type HostPage = Page<Size4KiB>;
    pub mod process_memory {
        pub use crate::kernel_support::{address_space::last_address_space, ProcessPageTable};
        pub fn is_cow_page(f: super::Flags) -> bool {
            f.contains(super::Flags::BIT_9)
        }
        pub fn make_cow_flags(mut f: super::Flags) -> super::Flags {
            f.remove(super::Flags::WRITABLE);
            f.insert(super::Flags::BIT_9);
            f
        }
    }
    pub mod anon_map {
        pub fn page_flags(prot: super::vma::Protection) -> super::Flags {
            let mut f = super::Flags::PRESENT | super::Flags::USER_ACCESSIBLE;
            if prot.contains(super::vma::Protection::WRITE) {
                f.insert(super::Flags::WRITABLE);
            }
            if !prot.contains(super::vma::Protection::EXEC) {
                f.insert(super::Flags::NO_EXECUTE);
            }
            f
        }
        /// No mmap of this fixture installs its pages in parts.
        pub fn reserved_page_absent(
            _: &super::address_space::AddressSpace, _: Option<&super::vma::Vma>, _: u64,
        ) -> bool {
            false
        }
        /// The kernel cleans an executable frame to the point of unification on
        /// ARM64; host memory needs no instruction-cache maintenance.
        pub fn sync_for_execution(_frames: impl IntoIterator<Item = super::Frame>) {}
    }
    pub mod arch_stub {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        pub struct VirtAddr(u64);
        impl VirtAddr {
            pub fn new(v: u64) -> Self {
                Self(v)
            }
            pub fn as_u64(self) -> u64 {
                self.0
            }
        }
        #[derive(Clone, Copy, Debug)]
        pub struct Page<T> {
            addr: VirtAddr,
            marker: core::marker::PhantomData<T>,
        }
        impl<T: Copy> Page<T> {
            pub fn containing_address(addr: VirtAddr) -> Self {
                Self {
                    addr: VirtAddr::new(addr.as_u64() & !4095),
                    marker: core::marker::PhantomData,
                }
            }
            pub fn start_address(self) -> VirtAddr {
                self.addr
            }
        }
        #[derive(Clone, Copy, Debug)]
        pub struct PageTableFlags(u64);
        impl PageTableFlags {
            pub const PRESENT: Self = Self(1);
            pub const USER_ACCESSIBLE: Self = Self(2);
            pub const WRITABLE: Self = Self(4);
            pub const BIT_9: Self = Self(512);
            pub const NO_EXECUTE: Self = Self(1 << 63);
            pub fn contains(self, o: Self) -> bool {
                self.0 & o.0 == o.0
            }
            pub fn insert(&mut self, o: Self) {
                self.0 |= o.0;
            }
            pub fn remove(&mut self, o: Self) {
                self.0 &= !o.0;
            }
        }
        impl core::ops::BitOr for PageTableFlags {
            type Output = Self;
            fn bitor(self, o: Self) -> Self {
                Self(self.0 | o.0)
            }
        }
        #[derive(Debug, Clone, Copy)]
        pub struct Size4KiB;
        #[derive(Debug, Clone, Copy)]
        pub struct PhysFrame<T = Size4KiB>(pub u64, pub core::marker::PhantomData<T>);
        impl<T> PhysFrame<T> {
            pub fn start_address(self) -> VirtAddr {
                VirtAddr::new(self.0)
            }
        }
    }
    #[cfg(target_arch = "aarch64")]
    pub type Frame = arch_stub::PhysFrame;
    #[cfg(target_arch = "x86_64")]
    pub type Frame = x86_64::structures::paging::PhysFrame;
    pub mod layout {
        pub const MMAP_REGION_START: u64 = 0x100000;
        pub const MMAP_REGION_END: u64 = 0x10000000;
        pub const USER_STACK_REGION_END: u64 = 1 << 47;
    }
    pub mod file_map {
        #[derive(Clone, Copy)]
        pub enum Access {
            Read,
            Write,
            Execute,
            Any,
        }
        #[derive(Debug, PartialEq, Eq)]
        pub enum FaultOutcome {
            NotFile,
            Resolved,
            Signal(u32),
            OutOfMemory,
            Again,
            Moving,
        }
        impl FaultOutcome {
            pub fn delivered(self) -> Self {
                match self {
                    Self::OutOfMemory => Self::Signal(crate::signal::constants::SIGKILL),
                    other => other,
                }
            }
        }
        #[derive(Debug)]
        pub struct Binding;
        impl Binding {
            /// No mapping of this fixture has a file.
            pub fn growth_to_wait_for(&self) -> Option<(std::sync::Arc<crate::fs::vfs::VNode>, u64)> {
                None
            }
        }
        pub enum MapState {}
        impl MapState {
            pub fn sized(&self) -> &crate::sync::Progress {
                match *self {}
            }
        }
    }
    pub use crate::host_vma as vma;
    pub fn physical_memory_offset() -> arch_stub::VirtAddr {
        arch_stub::VirtAddr::new(0)
    }
    pub mod frame_allocator {
        use crate::object::Frame;
        use std::collections::BTreeMap;
        use std::sync::{LazyLock, Mutex};
        #[repr(align(4096))]
        struct FrameBytes([u8; 4096]);
        static FRAMES: LazyLock<Mutex<BTreeMap<u64, (Box<FrameBytes>, u32)>>> =
            LazyLock::new(|| Mutex::new(BTreeMap::new()));
        pub fn allocate_frame() -> Frame {
            let mut bytes = Box::new(FrameBytes([0; 4096]));
            let key = bytes.0.as_mut_ptr() as u64;
            FRAMES.lock().unwrap().insert(key, (bytes, 0));
            #[cfg(target_arch = "aarch64")]
            {
                super::arch_stub::PhysFrame(key, core::marker::PhantomData)
            }
            #[cfg(target_arch = "x86_64")]
            {
                Frame::containing_address(x86_64::PhysAddr::new(key))
            }
        }
        pub struct Stats {
            pub free_frames: usize,
        }
        pub fn memory_stats() -> Stats {
            Stats { free_frames: 1 << 20 }
        }
        pub fn register(frame: Frame) {
            FRAMES
                .lock()
                .unwrap()
                .get_mut(&frame.start_address().as_u64())
                .unwrap()
                .1 += 1;
        }
        pub fn decref(frame: Frame) -> bool {
            let mut frames = FRAMES.lock().unwrap();
            let refs = &mut frames.get_mut(&frame.start_address().as_u64()).unwrap().1;
            assert!(*refs > 0);
            *refs -= 1;
            *refs == 0
        }
        pub fn is_allocated(frame: Frame) -> bool {
            FRAMES.lock().unwrap().contains_key(&frame.start_address().as_u64())
        }
        pub fn refs(frame: Frame) -> u32 {
            FRAMES
                .lock()
                .unwrap()
                .get(&frame.start_address().as_u64())
                .map_or(0, |f| f.1)
        }
        pub fn deallocate_frame(frame: Frame) {
            let entry = FRAMES
                .lock()
                .unwrap()
                .remove(&frame.start_address().as_u64())
                .unwrap();
            assert_eq!(entry.1, 0);
        }
    }
    pub mod frame_metadata {
        use super::{frame_allocator, Frame};
        pub fn frame_register(f: Frame) {
            frame_allocator::register(f);
        }
        pub fn frame_incref(f: Frame) {
            frame_allocator::register(f);
        }
        pub fn frame_is_shared(f: Frame) -> bool {
            frame_allocator::refs(f) > 1
        }
        pub fn frame_decref(f: Frame) -> bool {
            frame_allocator::decref(f)
        }
    }
}
mod kernel_support;
pub use kernel_support::process;
#[path = "../../../kernel/src/ipc/object.rs"]
pub mod ipc_object;
// procfs, exec, and inotify, which use the rest, are not here.
#[allow(unused_imports)]
#[path = "../../../kernel/src/ipc/shmem.rs"]
pub mod shm_kernel;
pub mod ipc {
    pub use crate::ipc_object as object;
    pub use crate::kernel_support::fd;
    pub use crate::{shm_kernel as shmem, sleep_mutex};
    pub mod wait {
        pub enum IpcDeadline {
            Never,
            Monotonic(u64),
        }
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum WaitEnd {
            Woken,
            TimedOut,
            Interrupted(u64),
        }
    }
}
pub use ipc::shmem as object;

#[path = "../../test-support/shm_mmap.rs"]
mod shm_mmap;
use shm_mmap::mmap_fd;
thread_local! { static CURRENT: std::cell::Cell<u64> = const { std::cell::Cell::new(1) }; }
thread_local! {
    /// The page table of each process has lost a record of what it maps.
    static REFUSE_UNMAP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
thread_local! { static REFUSE_MUNMAP: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) }; }
pub mod sysv;
static KERNEL_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn sizing_zeroes_growth_preserves_prefix_and_clears_shrunken_tail() {
    let obj = object::ShmObject::new(5, 0o600, Kuid::stored(1), Kgid::stored(2)).unwrap();
    obj.ensure_page(0).unwrap();
    let f = obj.frame_at(0).unwrap();
    let p = f.start_address().as_u64() as *mut u8;
    unsafe {
        assert_eq!(*p, 0);
        *p = 17;
        *p.add(4) = 42;
    }
    obj.resize(3).unwrap();
    obj.resize(8192).unwrap();
    unsafe {
        assert_eq!(*p, 17);
        assert_eq!(*p.add(4), 0);
    }
    obj.ensure_page(4096).unwrap();
    let second = obj.frame_at(4096).unwrap();
    unsafe {
        assert_eq!(*(second.start_address().as_u64() as *const u64), 0);
    }
    obj.resize(0).unwrap();
    assert!(obj.frame_at(0).is_none());
    assert_eq!(memory::frame_allocator::refs(f), 1);
    object::release_frame(f);
    object::release_frame(second);
}
#[test]
fn pte_references_survive_the_last_object_reference() {
    let obj = object::ShmObject::new(4096, 0o600, Kuid::stored(0), Kgid::stored(0)).unwrap();
    obj.ensure_page(0).unwrap();
    let f = obj.frame_at(0).unwrap();
    assert_eq!(memory::frame_allocator::refs(f), 2);
    drop(obj);
    assert_eq!(memory::frame_allocator::refs(f), 1);
    object::release_frame(f);
    assert_eq!(memory::frame_allocator::refs(f), 0);
}
#[test]
fn vma_split_preserves_object_offset_and_counts_live_tokens() {
    #[cfg(target_arch = "aarch64")]
    use memory::arch_stub::VirtAddr;
    use memory::vma::{MmapFlags, Protection, Vma};
    #[cfg(target_arch = "x86_64")]
    use x86_64::VirtAddr;
    let obj = object::ShmObject::new(8192, 0o600, Kuid::stored(0), Kgid::stored(0)).unwrap();
    let mut v = Vma::new(
        VirtAddr::new(0x100000),
        crate::memory::vma::RangeEnd::new(0x102000),
        Protection::READ,
        MmapFlags::SHARED,
    );
    v.shm = Some(object::ShmMapping::new(&obj));
    v.shm_offset = 4096;
    let piece = v.piece(VirtAddr::new(0x101000), v.end);
    assert_eq!(piece.shm_offset, 8192);
    assert_eq!(obj.attachments(), 2);
    let fork = piece.shm.as_ref().unwrap().fork(77);
    assert_eq!(obj.attachments(), 3);
    drop(v);
    drop(piece);
    assert_eq!(obj.attachments(), 1);
    drop(fork);
    assert_eq!(obj.attachments(), 0);
}
#[test]
fn eof_rounds_to_pages_and_invalid_resize_leaves_size_unchanged() {
    assert_eq!(object::page_count(0), Ok(0));
    assert_eq!(object::page_count(4097), Ok(2));
    assert_eq!(object::page_count(u64::MAX), Err(22));
    let obj = object::ShmObject::new(1, 0o600, Kuid::stored(0), Kgid::stored(0)).unwrap();
    assert!(!obj.resizing());
    obj.ensure_page(4095).unwrap();
    let f = obj.frame_at(4095).unwrap();
    object::release_frame(f);
    assert!(obj.frame_at(4096).is_none());
    assert_eq!(obj.resize(u64::MAX), Err(22));
    assert_eq!(obj.size(), 1);
}

thread_local! {
    static FAIL_PAGE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static PREPARED_FRAMES: std::cell::Cell<Option<Vec<memory::Frame>>> = const { std::cell::Cell::new(None) };
}
#[test]
fn large_sparse_resize_and_failed_first_touch_are_fallible() {
    let object = object::ShmObject::new(0, 0o600, Kuid::stored(1), Kgid::stored(2)).unwrap();
    object.resize(1 << 30).unwrap();
    assert_eq!(object.size(), 1 << 30);
    assert!(object.frame_at(0).is_none());
    assert!(object.frame_at((1 << 30) - 1).is_none());
    FAIL_PAGE.with(|f| f.set(true));
    assert_eq!(object.ensure_page(0), Err(12));
    assert_eq!(object.size(), 1 << 30);
    assert!(object.frame_at(0).is_none());
    object.ensure_page(0).unwrap();
    let frame = object.frame_at(0).unwrap();
    object::release_frame(frame);
}
#[test]
fn growing_zeroes_bytes_written_through_a_mapping_beyond_eof() {
    let obj = object::ShmObject::new(5, 0o600, Kuid::stored(1), Kgid::stored(2)).unwrap();
    obj.ensure_page(0).unwrap();
    let frame = obj.frame_at(0).unwrap();
    let p = frame.start_address().as_u64() as *mut u8;
    unsafe {
        *p.add(3) = 12;
        *p.add(5) = 99;
        *p.add(4000) = 42;
    }
    obj.resize(4096).unwrap();
    unsafe {
        assert_eq!(*p.add(3), 12);
        assert_eq!(*p.add(5), 0);
        assert_eq!(*p.add(4000), 0);
    }
    object::release_frame(frame);
}
/// The segment attached at `addr` in the current address space.
fn attached(addr: u64) -> Option<std::sync::Arc<object::ShmObject>> {
    let space = memory::address_space::current()?;
    let mapping = space.read();
    mapping.vmas.iter().find_map(|vma| {
        let hold = vma.shm.as_ref()?;
        (hold.attachment()?.address == addr).then(|| hold.object().clone())
    })
}
#[test]
fn mapping_origin_offset_and_maximum_permission_survive_splits() {
    use object::{MappingOrigin, ShmMapping};
    let obj = object::ShmObject::new(8192, 0o644, Kuid::stored(7), Kgid::stored(8)).unwrap();
    let ro = ShmMapping::with_origin(&obj, MappingOrigin::Mmap, false, true);
    assert!(!ro.may_write());
    assert!(!ro.clone().may_write());
    assert_eq!(ro.attachment(), None);
    let sysv = ShmMapping::with_origin(&obj, MappingOrigin::attached(0x10000), false, true);
    let attachment = sysv.attachment().unwrap();
    assert_eq!(attachment.address, 0x10000);
    assert_eq!(sysv.clone().attachment(), Some(attachment));
    assert_eq!(sysv.fork(78).attachment(), Some(attachment));
    let later = ShmMapping::with_origin(&obj, MappingOrigin::attached(0x10000), false, true);
    assert!(later.attachment().unwrap().number > attachment.number);
    assert!(!sysv.clone().may_write());
}
#[test]
fn mutable_metadata_checks_owner_groups_and_unlinked_link_count() {
    use fs::permissions::Credentials;
    let obj = object::ShmObject::new(0, 0o7644, Kuid::stored(7), Kgid::stored(8)).unwrap();
    let stranger = Credentials {
        euid: Kuid::stored(9),
        egid: Kgid::stored(8),
        groups: vec![],
        umask: 0,
        user_ns: process::user_ns::UserNs::FIRST,
    };
    let owner = Credentials {
        euid: Kuid::stored(7),
        egid: Kgid::stored(8),
        groups: vec![Kgid::stored(10)],
        umask: 0,
        user_ns: process::user_ns::UserNs::FIRST,
    };
    let root = Credentials {
        euid: Kuid::stored(0),
        egid: Kgid::stored(0),
        groups: vec![],
        umask: 0,
        user_ns: process::user_ns::UserNs::FIRST,
    };
    assert_eq!(obj.change(Mode(0o600), &stranger), Err(1));
    assert_eq!(obj.change(Owner(Some(Kuid::stored(9)), None), &owner), Err(1));
    obj.change(Mode(0o664), &owner).unwrap();
    obj.change(Owner(None, Some(Kgid::stored(10))), &owner).unwrap();
    assert_eq!(obj.metadata(), (0o664, Kuid::stored(7), Kgid::stored(10), true));
    obj.change(Mode(0o7777), &root).unwrap();
    obj.change(Owner(Some(Kuid::stored(11)), Some(Kgid::stored(12))), &root).unwrap();
    assert_eq!(obj.metadata(), (0o1777, Kuid::stored(11), Kgid::stored(12), true));
    obj.unlink();
    assert!(!obj.metadata().3);
}

/// utimensat(2), and what moves the times by itself.
#[test]
fn a_file_in_memory_has_times_and_they_can_be_set() {
    use attributes::TimesAccess;
    let obj = object::ShmObject::new(0, 0o644, Kuid::stored(7), Kgid::stored(8)).unwrap();
    let owner = fs::permissions::Credentials {
        euid: Kuid::stored(7), egid: Kgid::stored(8), groups: vec![], umask: 0, user_ns: process::user_ns::UserNs::FIRST,
    };
    let other = fs::permissions::Credentials { euid: Kuid::stored(9), ..owner.clone() };
    let at = |sec| Timestamp { sec, nsec: 5 };
    let seconds = || {
        let times = obj.times();
        (times.accessed.sec, times.modified.sec, times.changed.sec)
    };
    ACTIVITY_TIME.with(|t| t.set(100));
    obj.set_times(Some(at(1)), Some(at(2)), &owner, TimesAccess::Owner).unwrap();
    assert_eq!(seconds(), (1, 2, 100));
    obj.set_times(None, Some(at(3)), &owner, TimesAccess::Owner).unwrap();
    assert_eq!((seconds(), obj.times().modified), ((1, 3, 100), at(3)));
    assert_eq!(obj.set_times(Some(at(4)), None, &other, TimesAccess::Owner), Err(1));
    assert_eq!(obj.set_times(Some(at(4)), None, &other, TimesAccess::OwnerOrWrite), Err(13));
    ACTIVITY_TIME.with(|t| t.set(200));
    // Cut to the length that it has.
    obj.resize(0).unwrap();
    assert_eq!(seconds(), (1, 200, 200));
    ACTIVITY_TIME.with(|t| t.set(300));
    obj.change(Mode(0o600), &owner).unwrap();
    assert_eq!(seconds(), (1, 200, 300));
}

fn kernel_fixture() -> std::sync::MutexGuard<'static, ()> {
    // Each test resets the fixture, so a failed test does not poison the next.
    let lock = KERNEL_TEST.lock().unwrap_or_else(|e| e.into_inner());
    let mut manager = process::ProcessManager::default();
    for id in [1, 2] {
        manager.rows.insert(id, process::Process::new(id));
    }
    *process::manager() = Some(manager);
    CURRENT.with(|c| c.set(1));
    fs::permissions::CRED.with(|c| {
        *c.borrow_mut() = fs::permissions::Credentials {
            euid: Kuid::stored(0),
            egid: Kgid::stored(0),
            groups: vec![],
            umask: 0,
            user_ns: process::user_ns::UserNs::FIRST,
        }
    });
    lock
}
/// Row `tid`'s address space.
fn row_space(tid: u64) -> std::sync::Arc<memory::address_space::AddressSpace> {
    process::manager().as_ref().unwrap().rows[&tid].address_space.clone().unwrap()
}
/// The number of a space that a fork has made and not published.
fn new_space() -> u64 {
    memory::address_space::AddressSpace::new().id()
}
/// `prepare_population` as row `tid`'s thread calls it.
fn prepare_as(tid: u64, address: u64) -> Result<(), u64> {
    let was = CURRENT.with(|c| c.replace(tid));
    let prepared = object::prepare_population(address);
    CURRENT.with(|c| c.set(was));
    prepared
}
/// Production's populate step for one page of row `tid`: prepare outside the
/// mapping lock, then populate under it.
fn populate_as(tid: u64, address: u64) -> Option<Result<bool, u64>> {
    prepare_as(tid, address).unwrap();
    let space = row_space(tid);
    let populated = object::populate_page(&mut space.change_current(), address);
    populated
}
/// `object::open_path` by a caller that tells no watch of it.
fn open_path(path: &str, flags: u32, mode: u32, through: Option<&fs::vfs::mount_table::MountHold>) -> Option<syscall::SyscallResult> {
    object::open_path(path, flags, mode, through, &mut notify::Acted::new(0))
}
fn fd_number(r: Option<syscall::SyscallResult>) -> i32 {
    match r.unwrap() {
        syscall::SyscallResult::Ok(fd) => fd as i32,
        other => panic!("{other:?}"),
    }
}
fn ipc_file(fd: i32) -> std::sync::Arc<dyn ipc::object::IpcFile> {
    let g = process::manager();
    let p = g
        .as_ref()
        .unwrap()
        .rows
        .get(&CURRENT.with(|c| c.get()))
        .unwrap();
    let ipc::fd::FdKind::Ipc(file) = &p.fd_table.get(fd).unwrap().kind else {
        panic!("ipc fd expected")
    };
    file.clone()
}
#[test]
fn production_shrink_invalidates_both_processes_and_regrowth_uses_new_pages() {
    use memory::{
        file_map::{Access, FaultOutcome},
        vma::Protection,
        Addr,
    };
    let _lock = kernel_fixture();
    let obj = object::ShmObject::new(8192, 0o600, Kuid::stored(0), Kgid::stored(0)).unwrap();
    let a = object::map_object(&obj, 0, 8192, Protection::from_bits(3).unwrap(), false).unwrap();
    CURRENT.with(|c| c.set(2));
    let b = object::map_object(&obj, 0, 8192, Protection::from_bits(3).unwrap(), false).unwrap();
    for (tid, base) in [(1, a), (2, b)] {
        assert_eq!(populate_as(tid, base + 4096), Some(Ok(true)));
    }
    let old = obj.frame_at(4096).unwrap();
    unsafe {
        *(old.start_address().as_u64() as *mut u8) = 91;
    }
    obj.resize(4096).unwrap();
    for (tid, base) in [(1, a), (2, b)] {
        let space = row_space(tid);
        let p = space.read();
        let mut tables = space.tables();
        let table = tables.table.as_deref_mut().unwrap();
        assert!(table.translate(Addr::new(base + 4096)).is_none());
        assert_eq!(
            object::resolve_page(table, &p.vmas, base + 4096, Access::Read),
            FaultOutcome::Signal(7)
        );
    }
    obj.resize(8192).unwrap();
    for (tid, base) in [(1, a), (2, b)] {
        assert_eq!(populate_as(tid, base + 4096), Some(Ok(true)));
    }
    let new = obj.frame_at(4096).unwrap();
    assert_ne!(old.start_address(), new.start_address());
    unsafe {
        assert_eq!(*(new.start_address().as_u64() as *const u8), 0);
    }
    object::release_frame(old);
    object::release_frame(new);
}
#[test]
fn production_private_mapping_copies_and_preserves_the_canonical_page() {
    use memory::{
        file_map::{Access, FaultOutcome},
        vma::{MmapFlags, Protection},
        Addr,
    };
    let _lock = kernel_fixture();
    let fd = fd_number(open_path(
        "/dev/shm/private-regression",
        0xc2,
        0o644,
        None,
    ));
    ipc_file(fd).truncate(8192).unwrap();
    let readonly = fd_number(open_path("/dev/shm/private-regression", 0, 0, None));
    let private = match mmap_fd(
        readonly,
        0,
        8192,
        Protection::from_bits(3).unwrap(),
        MmapFlags::PRIVATE,
        0,
    )
    .unwrap()
    {
        syscall::SyscallResult::Ok(a) => a,
        other => panic!("{other:?}"),
    };
    prepare_as(1, private).unwrap();
    let canonical = {
        let space = row_space(1);
        let g = space.read();
        let v = &g
            .vmas[0];
        v.shm.as_ref().unwrap().object().frame_at(0).unwrap()
    };
    unsafe {
        *(canonical.start_address().as_u64() as *mut u8) = 7;
    }
    {
        let space = row_space(1);
        let p = space.read();
        let mut tables = space.tables();
        let table = tables.table.as_deref_mut().unwrap();
        assert_eq!(
            object::resolve_page(table, &p.vmas, private, Access::Read),
            FaultOutcome::Resolved
        );
        let (frame, flags) = table
            .get_page_info(memory::HostPage::containing_address(Addr::new(private)))
            .unwrap();
        assert_eq!(frame.start_address(), canonical.start_address());
        assert!(memory::process_memory::is_cow_page(flags));
        assert_eq!(
            object::resolve_page(table, &p.vmas, private, Access::Write),
            FaultOutcome::Resolved
        );
        let frame = table.translate(Addr::new(private)).unwrap();
        assert_ne!(frame.start_address(), canonical.start_address());
        unsafe {
            *(frame.start_address().as_u64() as *mut u8) = 99;
            assert_eq!(*(canonical.start_address().as_u64() as *const u8), 7);
        }
    }
    assert!(attached(private).is_none());
    object::release_frame(canonical);
    object::unlink_path("/dev/shm/private-regression");
}
#[test]
fn a_refused_install_leaves_a_sharers_reservation_of_its_slot() {
    // #3371 third review, Major 2. A thread an exec's kill marked is refused
    // its install, which gives the slot back; a CLONE_FILES sharer reserves
    // that number before the open's next hold. The open must not release it.
    let _lock = kernel_fixture();
    let path = "/dev/shm/refused-install-regression";
    process::manager().as_mut().unwrap().rows.get_mut(&1).unwrap().fd_table.refuse_marked = true;
    assert!(matches!(open_path(path, 0xc2, 0o600, None), Some(syscall::SyscallResult::Err(_))));
    {
        let g = process::manager();
        let table = &g.as_ref().unwrap().rows[&1].fd_table;
        let fd = table.sharer_slot.expect("the install was refused");
        assert!(table.is_reserved(fd), "the open released the sharer's reservation of slot {fd}");
    }
    object::unlink_path(path);
}
#[test]
fn production_namespace_reports_permissions_modes_links_and_directory_cookies() {
    use syscall::SyscallResult::{Err as Failure, Ok as Success};
    let _lock = kernel_fixture();
    let path = "/dev/shm/namespace-regression";
    let fd = fd_number(open_path(path, 0xc2, 0o7644, None));
    let file = ipc_file(fd);
    let mut st = syscall::fs::Stat::zeroed();
    file.fill_stat(&mut st);
    assert_eq!(st.st_mode, 0o107644);
    assert_eq!(
        open_path(path, syscall::fs::O_DIRECTORY, 0, None),
        Some(Failure(20))
    );
    let ro = fd_number(open_path(path, 0, 0, None));
    let addr = match mmap_fd(
        ro,
        0,
        8192,
        memory::vma::Protection::READ,
        memory::vma::MmapFlags::SHARED,
        0,
    )
    .unwrap()
    {
        Success(a) => a,
        r => panic!("{r:?}"),
    };
    {
        let space = row_space(1);
        let g = space.read();
        let v = g
            .vmas
            .iter()
            .find(|v| v.start.as_u64() == addr)
            .unwrap();
        assert!(!object::mprotect_allowed(v, memory::vma::Protection::WRITE));
    }
    fs::permissions::CRED.with(|c| c.borrow_mut().euid = Kuid::stored(100));
    assert_eq!(object::unlink_path(path), Some(Failure(1)));
    fs::permissions::CRED.with(|c| c.borrow_mut().euid = Kuid::stored(0));
    let through = fs::vfs::mount_table::MountHold(7);
    let directory = fd_number(open_path("/dev/shm", syscall::fs::O_DIRECTORY, 0, Some(&through)));
    // The descriptor has the mount as soon as it is installed.
    assert_eq!(process::manager().as_ref().unwrap().rows[&1].fd_table.get(directory).unwrap().mount, Some(through));
    let dir = ipc_file(directory);
    let mut small = [0u8; 24];
    assert_eq!(dir.getdents(0, small.len()), Err(14)); // copy failure retains cookie
    assert_eq!(dir.getdents(small.as_mut_ptr() as u64, small.len()), Ok(24));
    assert_eq!(u64::from_ne_bytes(small[..8].try_into().unwrap()), 0x1000);
    assert_eq!(&small[19..21], b".\0");
    assert_eq!(dir.getdents(small.as_mut_ptr() as u64, small.len()), Ok(24));
    assert_eq!(&small[19..22], b"..\0");
    let mut bytes = [0u8; 4096];
    let n = dir
        .getdents(bytes.as_mut_ptr() as u64, bytes.len())
        .unwrap() as usize;
    assert!(bytes[..n]
        .windows(b"namespace-regression".len())
        .any(|s| s == b"namespace-regression"));
    assert_eq!(dir.getdents(bytes.as_mut_ptr() as u64, bytes.len()), Ok(0));
    let cred = fs::permissions::Credentials::current(false).unwrap();
    assert_eq!(object::access_path(path, 4, &cred), Some(Success(0)));
    file.change(Mode(0o600), &cred).unwrap();
    file.change(Owner(Some(Kuid::stored(7)), Some(Kgid::stored(8))), &cred).unwrap();
    file.fill_stat(&mut st);
    assert_eq!((st.st_mode, st.st_uid, st.st_gid), (0o100600, Kuid::stored(7), Kgid::stored(8)));
    assert_eq!(object::unlink_path(path), Some(Success(0)));
    file.fill_stat(&mut st);
    assert_eq!(st.st_nlink, 0);
}
#[test]
fn production_split_sysv_attachment_uses_original_address_and_offset() {
    use memory::{vma::Protection, Addr};
    let _lock = kernel_fixture();
    let obj = object::ShmObject::new(8192, 0o600, Kuid::stored(0), Kgid::stored(0)).unwrap();
    let base = object::map_object(&obj, 0, 8192, Protection::READ, false).unwrap();
    {
        let space = row_space(1);
        let mut p = space.write();
        let suffix = p.vmas[0].piece(Addr::new(base + 4096), crate::memory::vma::RangeEnd::new(base + 8192));
        p.vmas[0] = suffix;
    }
    assert!(std::sync::Arc::ptr_eq(
        &attached(base).unwrap(),
        &obj
    ));
    assert!(attached(base + 4096).is_none());
}

#[test]
fn unpublished_fork_stays_visible_until_child_publication() {
    use memory::fork_copy::CopyChecked;

    struct ParentTable;
    impl CopyChecked for ParentTable {
        fn copy_root(&self) -> u64 {
            0x1000
        }
    }

    let _lock = kernel_fixture();
    let mut claim = memory::fork_copy::CopyClaim::take(0x1000, 0x2000);
    assert!(memory::fork_copy::claimed(0x1000));
    assert!(!memory::fork_copy::copying(0x1000));
    assert!(memory::fork_copy::forming(0x2000));
    // A claim alone refuses no mutator; the copy, inside it, does.
    ParentTable.assert_not_copying();
    claim.begin_copy();
    assert!(memory::fork_copy::copying(0x1000));
    claim.finish_copy();
    assert!(!memory::fork_copy::copying(0x1000));
    ParentTable.await_copy();
    assert!(memory::fork_copy::claimed(0x1000));
    claim.end_copy();
    memory::fork_copy::wait_for_claim(0x1000);
    assert!(!memory::fork_copy::claimed(0x1000));
    assert!(memory::fork_copy::forming(0x2000));
    drop(claim);
    assert!(!memory::fork_copy::forming(0x2000));
}
/// A shrink meets a fork that waits for this CPU to go on.
#[test]
fn a_shrink_gives_its_cpu_up_to_the_fork_it_waits_for() {
    let _lock = kernel_fixture();
    let obj = object::ShmObject::new(2 * 4096, 0o600, Kuid::stored(0), Kgid::stored(0)).unwrap();
    let child = new_space();
    let mut claim = memory::fork_copy::CopyClaim::take(0x3000, child);
    task::park::PARKED.set(Some(Box::new(move || {
        claim.begin_copy();
        claim.end_copy();
        let manager = process::manager();
        drop(claim);
        drop(manager);
    })));
    obj.resize(4096).unwrap();
    assert!(task::park::PARKED.with_borrow(Option::is_none), "the shrink did not wait for the fork");
    assert!(!memory::fork_copy::forming(child));
}
/// Another thread touches a page while a shrink of its object waits for a fork. "Resolved"
/// would run the access again at once, and with that keep the shrink from this CPU.
#[test]
fn a_page_of_an_object_that_is_being_resized_is_not_resolved() {
    use memory::{file_map::{Access, FaultOutcome}, vma::Protection};
    let _lock = kernel_fixture();
    let obj = object::ShmObject::new(2 * 4096, 0o600, Kuid::stored(0), Kgid::stored(0)).unwrap();
    let base = object::map_object(&obj, 0, 2 * 4096, Protection::from_bits(3).unwrap(), false).unwrap();
    let touch = move || {
        let space = row_space(1);
        let mapping = space.read();
        let mut tables = space.tables();
        object::resolve_page(tables.table.as_deref_mut().unwrap(), &mapping.vmas, base, Access::Write)
    };
    let claim = memory::fork_copy::CopyClaim::take(0x3000, new_space());
    task::park::PARKED.set(Some(Box::new(move || {
        let outcome = touch();
        assert!(row_space(1).tables().table.as_deref().unwrap().pages.is_empty());
        assert_ne!(outcome, FaultOutcome::Resolved, "a fault without a page runs again at once");
        drop(claim);
    })));
    obj.resize(4096).unwrap();
    assert!(task::park::PARKED.with_borrow(Option::is_none), "the shrink did not wait for the fork");
    // The size stands again, and the page has yet to be prepared.
    assert_ne!(touch(), FaultOutcome::Resolved, "a fault without a page runs again at once");
    obj.ensure_page(0).unwrap();
    assert_eq!(touch(), FaultOutcome::Resolved);
}

/// The page that a thread needs is of an object that another one resizes. That one is of a
/// lower class, on the same CPU, and goes on only when the first sleeps. It is woken however
/// the resize ends.
#[test]
fn a_fault_and_a_population_sleep_until_a_resize_ends() {
    use memory::{address_space::Lookup, fault_wait, file_map::Access, vma::Protection};
    // Numbered before the fixture's processes, so the walk comes to it before it can fail.
    let child = new_space();
    let _lock = kernel_fixture();
    for (fails, faults) in [(false, false), (false, true), (true, false), (true, true)] {
        let obj = object::ShmObject::new(2 * 4096, 0o600, Kuid::stored(0), Kgid::stored(0)).unwrap();
        let base = object::map_object(&obj, 0, 2 * 4096, Protection::from_bits(3).unwrap(), false).unwrap();
        assert_eq!(populate_as(1, base + 4096), Some(Ok(true)));
        let claim = memory::fork_copy::CopyClaim::take(0x3000, child);
        let resize = std::thread::spawn({
            let obj = obj.clone();
            move || {
                REFUSE_UNMAP.set(fails);
                obj.resize(4096)
            }
        });
        while !obj.resizing() {
            assert!(!resize.is_finished(), "the resize did not wait for the fork");
            std::thread::yield_now();
        }
        assert_eq!(populate_as(1, base), Some(Ok(false)), "the page was given out in a resize");
        // The fork that the resize waits for goes on now, and the resize with it.
        task::park::PARKED.set(Some(Box::new(move || drop(claim))));
        let space = row_space(1);
        if faults {
            let mapping = space.read();
            let outcome = {
                let mut tables = space.tables();
                object::resolve_page(tables.table.as_deref_mut().unwrap(), &mapping.vmas, base, Access::Write)
            };
            let Lookup::Wait(target, seen) = fault_wait::lookup_of(&space, &mapping, base, outcome) else {
                panic!("the fault has nothing to sleep on");
            };
            drop(mapping);
            target.as_ref().wait_past(seen);
        } else {
            fault_wait::wait_to_populate(&space, base).unwrap();
        }
        assert!(!obj.resizing(), "the sleep ended before the resize");
        assert_eq!(resize.join().unwrap(), if fails { Err(12) } else { Ok(()) });
        assert_eq!(populate_as(1, base), Some(Ok(true)));
        row_space(1).write().vmas.clear();
    }
}

/// Two threads read one open /dev/shm, and the first faults as it takes its entries. It can
/// be of a lower class than the second, which has to sleep.
#[test]
fn a_reader_of_the_directory_sleeps_while_another_has_its_place() {
    use std::{sync::Arc, time::{Duration, Instant}};
    let _lock = kernel_fixture();
    for name in ["/dev/shm/sleep_a", "/dev/shm/sleep_b"] {
        fd_number(open_path(name, 0x42, 0o600, None));
    }
    let dir = ipc_file(fd_number(open_path("/dev/shm", syscall::fs::O_DIRECTORY, 0, None)));
    let read = |dir: &Arc<dyn ipc::object::IpcFile>| {
        let mut entry = [0u8; 24];
        (dir.getdents(entry.as_mut_ptr() as u64, entry.len()), u64::from_ne_bytes(entry[8..16].try_into().unwrap()))
    };
    let second = Arc::new(std::sync::Mutex::new(None));
    syscall::userptr::BEFORE_WRITE.set(Some(Box::new({
        let (dir, second) = (dir.clone(), second.clone());
        move || {
            let start = Instant::now();
            let thread = std::thread::spawn(move || {
                // The first reader, for which only this thread's sleep leaves the CPU.
                task::park::PARKED.set(Some(Box::new(|| ())));
                read(&dir)
            });
            while masked::sleepers() == 0 && !thread.is_finished() {
                assert!(start.elapsed() < Duration::from_secs(10), "the second reader neither sleeps nor ends");
                std::thread::yield_now();
            }
            assert!(!thread.is_finished(), "the second reader did not sleep");
            *second.lock().unwrap() = Some(thread);
        }
    })));
    let first = read(&dir);
    let second = second.lock().unwrap().take().unwrap().join().unwrap();
    assert_eq!((first.0, second.0), (Ok(24), Ok(24)));
    assert_ne!(first.1, second.1, "two readers got the same entry");
}

/// Other processes exec, or fork, each time that a walk comes to a space: there is always
/// another one after it. The walk ends with those that there were when it began.
#[test]
fn a_walk_ends_while_new_spaces_come_without_end() {
    use memory::{address_space, fork_copy::CopyClaim, space_walk::SpaceWalk, vma::Protection};
    fn on_read(space: u64, left: u32, forks: bool) {
        assert!(left != 0, "the walk goes after spaces that were made since it began");
        address_space::BEFORE_READ.set(Some((space, Box::new(move || {
            let new = process::Process::new(2);
            let id = new.space().id();
            if forks {
                CLAIMS.with_borrow_mut(|claims| claims.push(CopyClaim::take(0x5000 + id * 0x1000, id)));
            } else {
                process::manager().as_mut().unwrap().rows.insert(2, new);
            }
            on_read(id, left - 1, forks);
        }))));
    }
    thread_local! { static CLAIMS: std::cell::RefCell<Vec<CopyClaim>> = const { std::cell::RefCell::new(Vec::new()) }; }
    for forks in [false, true] {
        let _lock = kernel_fixture();
        let obj = object::ShmObject::new(2 * 4096, 0o600, Kuid::stored(0), Kgid::stored(0)).unwrap();
        let base = object::map_object(&obj, 0, 2 * 4096, Protection::from_bits(3).unwrap(), false).unwrap();
        assert_eq!(populate_as(1, base + 4096), Some(Ok(true)));
        on_read(row_space(2).id(), 100, forks);
        obj.resize(4096).unwrap();
        assert!(row_space(1).tables().table.as_deref().unwrap().pages.is_empty());
        assert!(address_space::BEFORE_READ.take().is_some());
        CLAIMS.take();

        // The walk of `window::mem::revoke_claim`, which waits for no fork.
        on_read(row_space(2).id(), 100, false);
        let mut walk = SpaceWalk::new();
        while let Some(space) = { let manager = process::manager(); walk.next_row(manager.as_ref().unwrap()) } {
            drop(space.read());
            walk.walked(&space);
        }
        address_space::BEFORE_READ.take();
    }
}

/// A process forks when a shrink has begun and has yet to reach it. The child has its number
/// after the shrink's last, so nobody looks for the object's pages there.
#[test]
fn a_fork_in_a_shrink_copies_no_page_that_the_object_loses() {
    use memory::{address_space, vma::Protection};
    let _lock = kernel_fixture();
    let obj = object::ShmObject::new(4 * 4096, 0o600, Kuid::stored(0), Kgid::stored(0)).unwrap();
    CURRENT.set(2);
    let base = object::map_object(&obj, 0, 4 * 4096, Protection::from_bits(3).unwrap(), false).unwrap();
    for page in 0..4 {
        assert_eq!(populate_as(2, base + page * 4096), Some(Ok(true)));
    }
    CURRENT.set(1);
    let parent = row_space(2);
    {
        // munmap(2) of the second page leaves two mappings, the later one with an offset.
        let mut mapping = parent.write();
        let whole = mapping.vmas.pop().unwrap();
        let at = |page: u64| base + page * 4096;
        for (from, to) in [(0, 1), (2, 4)] {
            let (from, to) = (memory::Addr::new(at(from)), memory::vma::RangeEnd::new(at(to)));
            mapping.vmas.push(whole.piece(from, to));
        }
    }
    let left_out = |space: &address_space::AddressSpace| {
        space.read().vmas.iter().filter_map(object::not_for_a_fork).collect::<Vec<_>>()
    };
    assert_eq!(left_out(&parent), []);
    address_space::BEFORE_READ.set(Some((parent.id(), Box::new({
        let parent = parent.clone();
        move || {
            let child = process::Process::new(3);
            let skip = left_out(&parent);
            assert_eq!(skip, [(base + 3 * 4096, base + 4 * 4096)]);
            {
                let space = child.space();
                let (from, mut to) = (parent.tables(), space.tables());
                for (&at, &(frame, flags)) in &from.table.as_deref().unwrap().pages {
                    if !skip.iter().any(|&(start, end)| (start..end).contains(&at)) {
                        memory::frame_metadata::frame_incref(frame);
                        to.table.as_deref_mut().unwrap().pages.insert(at, (frame, flags));
                    }
                }
            }
            process::manager().as_mut().unwrap().rows.insert(3, child);
        }
    }))));
    obj.resize(2 * 4096 + 1).unwrap();
    assert!(address_space::BEFORE_READ.take().is_none(), "the parent did not fork");
    assert_eq!(left_out(&parent), []);
    for row in [2, 3] {
        let space = row_space(row);
        let pages: Vec<_> = space.tables().table.as_deref().unwrap().pages.keys().copied().collect();
        assert_eq!(pages, [0, 1, 2].map(|page| base + page * 4096), "process {row}");
    }
}

/// Just before a shrink reaches a process, that forks. Process numbers come around, and
/// clone3(2) can choose one, so the child's can be below its parent's. The child's space can
/// also have its number long before the fork, and other processes come in between.
#[test]
fn a_shrink_finds_the_child_of_a_fork_whatever_its_process_number() {
    use memory::{address_space, vma::Protection};
    const PARENT: u64 = 100_000;
    let _lock = kernel_fixture();
    for child in [500, 200_000] {
        for parent_ends in [false, true] {
            let rows = |f: &mut dyn FnMut(&mut std::collections::BTreeMap<u64, process::Process>)| {
                f(&mut process::manager().as_mut().unwrap().rows)
            };
            let made = std::cell::RefCell::new([Some(process::Process::new(PARENT)), Some(process::Process::new(child))]);
            // These two have their spaces' numbers after the child's.
            rows(&mut |rows| {
                rows.insert(PARENT, made.borrow_mut()[0].take().unwrap());
                rows.insert(600, process::Process::new(600));
                rows.insert(300_000, process::Process::new(300_000));
            });
            let forked = made.borrow_mut()[1].take().unwrap();
            let obj = object::ShmObject::new(2 * 4096, 0o600, Kuid::stored(0), Kgid::stored(0)).unwrap();
            CURRENT.set(PARENT);
            let base = object::map_object(&obj, 0, 2 * 4096, Protection::from_bits(3).unwrap(), false).unwrap();
            for page in 0..2 {
                assert_eq!(populate_as(PARENT, base + page * 4096), Some(Ok(true)));
            }
            CURRENT.set(1);
            let parent = row_space(PARENT);
            address_space::BEFORE_READ.set(Some((parent.id(), Box::new({
                let parent = parent.clone();
                move || {
                    let space = forked.address_space.clone().unwrap();
                    let mut claim = memory::fork_copy::CopyClaim::take(1, space.id());
                    {
                        let (from, mut to) = (parent.write(), space.write());
                        to.vmas = from.vmas.iter().map(|vma| vma.piece(vma.start, vma.end)).collect();
                        let (from, mut to) = (parent.tables(), space.tables());
                        for (&at, &(frame, flags)) in &from.table.as_deref().unwrap().pages {
                            memory::frame_metadata::frame_incref(frame);
                            to.table.as_deref_mut().unwrap().pages.insert(at, (frame, flags));
                        }
                    }
                    claim.end_copy();
                    let mut manager = process::manager();
                    let rows = &mut manager.as_mut().unwrap().rows;
                    rows.insert(child, forked);
                    if parent_ends {
                        rows.remove(&PARENT);
                    }
                    drop(claim);
                }
            }))));
            obj.resize(4096).unwrap();
            assert!(address_space::BEFORE_READ.take().is_none(), "the parent did not fork");
            let space = row_space(child);
            let pages: Vec<_> = space.tables().table.as_deref().unwrap().pages.keys().copied().collect();
            assert_eq!(pages, [base], "process {child} keeps a page that the object has lost");
            rows(&mut |rows| rows.retain(|&pid, _| pid < 500));
        }
    }
}

#[test]
fn shrink_crosses_the_invalidation_chunk_boundary() {
    use memory::{vma::Protection, Addr};
    let _lock = kernel_fixture();
    let obj = object::ShmObject::new(70 * 4096, 0o600, Kuid::stored(0), Kgid::stored(0)).unwrap();
    let base =
        object::map_object(&obj, 0, 70 * 4096, Protection::from_bits(3).unwrap(), false).unwrap();
    for page in 0..70 {
        assert_eq!(populate_as(1, base + page * 4096), Some(Ok(true)));
    }
    assert_eq!(obj.allocated_pages(), 70);
    obj.resize(0).unwrap();
    assert_eq!(obj.allocated_pages(), 0);
    let space = row_space(1);
    let tables = space.tables();
    let table = tables.table.as_deref().unwrap();
    for page in 0..70 {
        assert!(table.translate(Addr::new(base + page * 4096)).is_none());
    }
}

/// A shrink that reports ENOMEM leaves the file as it was, so it must not
/// have discarded a private copy past the new EOF: the next fault would read
/// the shared page again and lose the private write. With each allocation
/// refused in turn, a refused shrink keeps 70 of 70 private copies, and one
/// that succeeds keeps none. 70 pages cross the 64-page invalidation chunk.
#[test]
fn a_refused_shrink_discards_no_private_copy() {
    use memory::{
        file_map::{Access, FaultOutcome},
        vma::{MmapFlags, Protection},
        Addr,
    };
    const PAGES: u64 = 70;
    let path = "/dev/shm/refused-shrink";
    for n in 0.. {
        let _lock = kernel_fixture();
        let fd = fd_number(open_path(path, 0xc2, 0o644, None));
        let file = ipc_file(fd);
        file.truncate(PAGES * 4096).unwrap();
        let prot = Protection::from_bits(3).unwrap();
        let private = match mmap_fd(fd, 0, PAGES * 4096, prot, MmapFlags::PRIVATE, 0).unwrap() {
            syscall::SyscallResult::Ok(a) => a,
            other => panic!("{other:?}"),
        };
        for page in 0..PAGES {
            let address = private + page * 4096;
            prepare_as(1, address).unwrap();
            let space = row_space(1);
            let p = space.read();
            let mut tables = space.tables();
            let table = tables.table.as_deref_mut().unwrap();
            for access in [Access::Read, Access::Write] {
                assert_eq!(object::resolve_page(table, &p.vmas, address, access), FaultOutcome::Resolved);
            }
            let frame = table.translate(Addr::new(address)).unwrap();
            unsafe {
                *(frame.start_address().as_u64() as *mut u8) = 0x5a;
            }
        }
        // The host's stand-ins for the space locks allocate on their first
        // lock; the kernel's do not. Take both rows' locks once first.
        for tid in [1, 2] {
            let space = row_space(tid);
            drop(space.read());
            drop(space.tables());
        }
        let (result, injected) = fail_alloc::fail_nth(n, || file.truncate(0));
        let kept = {
            let space = row_space(1);
            let tables = space.tables();
            let table = tables.table.as_deref().unwrap();
            (0..PAGES)
                .filter(|page| {
                    table.translate(Addr::new(private + page * 4096)).is_some_and(|frame| unsafe {
                        *(frame.start_address().as_u64() as *const u8) == 0x5a
                    })
                })
                .count()
        };
        match result {
            Ok(()) => assert_eq!(kept, 0, "n={n}"),
            Err(e) => {
                assert_eq!(e, 12, "n={n}");
                assert_eq!(kept, PAGES as usize, "n={n}: a refused shrink discarded private copies");
            }
        }
        assert_eq!(object::unlink_path(path), Some(syscall::SyscallResult::Ok(0)));
        if !injected {
            assert_eq!(result, Ok(()));
            break;
        }
    }
}

#[test]
fn shared_api_records_attach_detach_and_fixed_noreplace_preserves_existing_mapping() {
    use memory::vma::Protection;
    let _lock = kernel_fixture();
    let obj = object::ShmObject::new(8192, 0o600, Kuid::stored(0), Kgid::stored(0)).unwrap();
    ACTIVITY_TIME.with(|t| t.set(100));
    let mapping = object::ShmMapping::new(&obj);
    assert_eq!(obj.activity(), (100, 0, 77));
    ACTIVITY_TIME.with(|t| t.set(101));
    let cloned = mapping.fork(77);
    assert_eq!(obj.activity(), (101, 0, 77));
    ACTIVITY_TIME.with(|t| t.set(102));
    drop(cloned);
    assert_eq!(obj.activity(), (101, 102, 77));
    // The hold of child 78 goes in a teardown that this process, 77, runs, and a
    // split of it is still 78's.
    let mut child = mapping.fork(78);
    let (piece, moved) = (child.clone(), child.replacement());
    drop((child, piece));
    obj.detached_by_caller();
    assert_eq!(obj.activity().2, 77);
    drop(moved);
    assert_eq!(obj.activity().2, 78);
    drop(mapping);
    let base = object::map_object_noreplace(&obj, 0x100000, 8192, Protection::READ).unwrap();
    let other = object::ShmObject::new(8192, 0o600, Kuid::stored(0), Kgid::stored(0)).unwrap();
    assert_eq!(
        object::map_object_noreplace(&other, base, 8192, Protection::READ),
        Err(17)
    );
    assert!(std::sync::Arc::ptr_eq(
        &attached(base).unwrap(),
        &obj
    ));
}

/// mmap(2): MAP_32BIT puts a mapping into the first 2 gigabytes, on x86-64 alone,
/// and is ignored with a fixed address. No mapping can lie there, so it fails.
#[test]
fn a_mapping_for_the_first_2_gigabytes_never_lands_above_them() {
    const MAP_32BIT: u32 = 0x40;
    let _lock = kernel_fixture();
    let file = ipc_file(fd_number(open_path("/dev/shm/first-2-gb", 0xc2, 0o600, None)));
    file.truncate(8192).unwrap();
    let map = |addr, flags| {
        let flags = memory::vma::MmapFlags::from_bits_truncate(flags);
        object::mmap_shm(file.clone(), addr, 4096, memory::vma::Protection::READ, flags, 0)
    };
    let syscall::SyscallResult::Ok(free) = map(0, 1) else { panic!("no mapping") };
    let hint = free - 4096;
    for addr in [0, hint] {
        let at = map(addr, 1 | MAP_32BIT);
        assert_eq!(at == syscall::SyscallResult::Err(12), cfg!(target_arch = "x86_64"), "{at:?}");
    }
    // MAP_FIXED.
    assert_eq!(map(free, 0x11 | MAP_32BIT), syscall::SyscallResult::Ok(free));
}

/// personality(2): under READ_IMPLIES_EXEC a readable mapping of shared memory
/// is executable, and one without PROT_READ is not.
#[test]
fn readable_shared_memory_is_executable_under_read_implies_exec() {
    let _lock = kernel_fixture();
    let file = ipc_file(fd_number(open_path("/dev/shm/reads-execute", 0xc2, 0o600, None)));
    file.truncate(4096).unwrap();
    let given = |prot| {
        let flags = memory::vma::MmapFlags::from_bits_truncate(1);
        let at = object::mmap_shm(file.clone(), 0, 4096, memory::vma::Protection::from_bits_truncate(prot), flags, 0);
        let syscall::SyscallResult::Ok(at) = at else { panic!("no mapping: {at:?}") };
        let space = memory::address_space::current().unwrap();
        let space = space.change_current();
        space.mapping.vma_at(at).unwrap().prot.bits()
    };
    assert_eq!([1, 2, 3].map(given), [1, 2, 3]);
    memory::address_space::READS_EXECUTE.set(true);
    let shown = [1, 2, 3].map(given);
    memory::address_space::READS_EXECUTE.set(false);
    assert_eq!(shown, [5, 2, 7]);
}

thread_local! {
    static FSIZE_LIMIT:std::cell::Cell<u64>=const{std::cell::Cell::new(u64::MAX)};
    static FSIZE_SIGNAL:std::cell::Cell<bool>=const{std::cell::Cell::new(false)};
}
#[test]
fn shm_ftruncate_obeys_file_size_limit_without_changing_the_object() {
    let _lock = kernel_fixture();
    let fd = fd_number(open_path("/dev/shm/fsize-regression", 0xc2, 0o600, None));
    let file = ipc_file(fd);
    file.truncate(8).unwrap();
    FSIZE_LIMIT.with(|f| f.set(16));
    FSIZE_SIGNAL.with(|f| f.set(false));
    assert_eq!(file.truncate(32), Err(27));
    assert!(FSIZE_SIGNAL.with(|f| f.get()));
    let mut stat = syscall::fs::Stat::zeroed();
    file.fill_stat(&mut stat);
    assert_eq!(stat.st_size, 8);
    FSIZE_LIMIT.with(|f| f.set(u64::MAX));
    object::unlink_path("/dev/shm/fsize-regression");
}

#[test]
fn protecting_the_second_page_of_a_none_mapping_uses_object_page_one() {
    use memory::{vma::Protection, Addr};
    let _lock = kernel_fixture();
    let obj = object::ShmObject::new(8192, 0o600, Kuid::stored(0), Kgid::stored(0)).unwrap();
    obj.ensure_page(0).unwrap();
    obj.ensure_page(4096).unwrap();
    let first = obj.frame_at(0).unwrap();
    let second = obj.frame_at(4096).unwrap();
    unsafe {
        *(first.start_address().as_u64() as *mut u8) = 11;
        *(second.start_address().as_u64() as *mut u8) = 22;
    }
    let base = object::map_object(&obj, 0, 8192, Protection::NONE, false).unwrap();
    {
        let space = row_space(1);
        let mut p = space.write();
        let prefix = p.vmas[0].piece(Addr::new(base), crate::memory::vma::RangeEnd::new(base + 4096));
        let mut middle = p.vmas[0].piece(Addr::new(base + 4096), crate::memory::vma::RangeEnd::new(base + 8192));
        middle.prot = Protection::READ;
        p.vmas[0] = middle;
        p.vmas.push(prefix);
    }
    prepare_as(1, base + 4096).unwrap();
    {
        let space = row_space(1);
        let mut p = space.change_current();
        assert_eq!(object::populate_page(&mut p, base + 4096), Some(Ok(true)));
        let frame = p
            .tables
            .table
            .as_deref()
            .unwrap()
            .translate(Addr::new(base + 4096))
            .unwrap();
        assert_eq!(frame.start_address(), second.start_address());
        unsafe {
            assert_eq!(*(frame.start_address().as_u64() as *const u8), 22);
        }
    }
    object::release_frame(first);
    object::release_frame(second);
}

#[test]
fn private_readonly_pages_require_an_upgrade_before_lazy_cow() {
    use memory::{
        file_map::{Access, FaultOutcome},
        vma::{MmapFlags, Protection},
        Addr, HostPage,
    };
    let _lock = kernel_fixture();
    let fd = fd_number(open_path(
        "/dev/shm/private-ro-upgrade",
        0xc2,
        0o644,
        None,
    ));
    ipc_file(fd).truncate(4096).unwrap();
    let ro = fd_number(open_path("/dev/shm/private-ro-upgrade", 0, 0, None));
    let base = match mmap_fd(ro, 0, 4096, Protection::READ, MmapFlags::PRIVATE, 0).unwrap()
    {
        syscall::SyscallResult::Ok(a) => a,
        r => panic!("{r:?}"),
    };
    prepare_as(1, base).unwrap();
    let space = row_space(1);
    let mut p = space.write();
    let mut tables = space.tables();
    let table = tables.table.as_deref_mut().unwrap();
    assert_eq!(
        object::resolve_page(table, &p.vmas, base, Access::Read),
        FaultOutcome::Resolved
    );
    let (canonical, flags) = table
        .get_page_info(HostPage::containing_address(Addr::new(base)))
        .unwrap();
    assert!(!memory::process_memory::is_cow_page(flags));
    assert_eq!(
        object::resolve_page(table, &p.vmas, base, Access::Write),
        FaultOutcome::Signal(11)
    );
    assert_eq!(
        object::protect_page(table, &p.vmas[0], base, Protection::from_bits(3).unwrap()),
        Ok(true)
    );
    assert_eq!(
        table.translate(Addr::new(base)).unwrap().start_address(),
        canonical.start_address()
    );
    assert!(memory::process_memory::is_cow_page(
        table
            .get_page_info(HostPage::containing_address(Addr::new(base)))
            .unwrap()
            .1
    ));
    p.vmas[0].prot = Protection::from_bits(3).unwrap();
    FAIL_COW_ALLOC.with(|f| f.set(true));
    assert_eq!(
        {
            let outcome = object::resolve_page(table, &p.vmas, base, Access::Write);
            assert!(matches!(outcome, FaultOutcome::OutOfMemory));
            outcome.delivered()
        },
        FaultOutcome::Signal(9)
    );
    assert_eq!(
        object::resolve_page(table, &p.vmas, base, Access::Write),
        FaultOutcome::Resolved
    );
    let private = table.translate(Addr::new(base)).unwrap();
    assert_ne!(private.start_address(), canonical.start_address());
    unsafe {
        *(private.start_address().as_u64() as *mut u8) = 99;
        assert_eq!(*(canonical.start_address().as_u64() as *const u8), 0);
    }
    object::protect_page(table, &p.vmas[0], base, Protection::READ).unwrap();
    p.vmas[0].prot = Protection::READ;
    assert!(!memory::process_memory::is_cow_page(
        table
            .get_page_info(HostPage::containing_address(Addr::new(base)))
            .unwrap()
            .1
    ));
    assert_eq!(
        object::resolve_page(table, &p.vmas, base, Access::Write),
        FaultOutcome::Signal(11)
    );
    drop((tables, p));
    object::unlink_path("/dev/shm/private-ro-upgrade");
}

thread_local! {static FAIL_COW_ALLOC:std::cell::Cell<bool>=const{std::cell::Cell::new(false)};}

#[test]
fn adversarial_sparse_indices_cannot_exhaust_tree_depth() {
    // Increasing index/priority subsequence of the old public SplitMix treap.
    fn old_priority(mut x: u64) -> u64 {
        x = x.wrapping_add(0x9e3779b97f4a7c15);
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
        x ^ (x >> 31)
    }
    let obj = object::ShmObject::new(16384 * 4096, 0o600, Kuid::stored(0), Kgid::stored(0)).unwrap();
    let mut tails: Vec<(u64, usize)> = Vec::new();
    let mut previous = vec![None; 16384];
    for index in 0..16384 {
        let p = old_priority(index as u64);
        let at = tails.partition_point(|(v, _)| *v < p);
        previous[index] = at.checked_sub(1).map(|k| tails[k].1);
        if at == tails.len() {
            tails.push((p, index));
        } else {
            tails[at] = (p, index);
        }
    }
    let mut indices = Vec::new();
    let mut at = Some(tails.last().unwrap().1);
    while let Some(i) = at {
        indices.push(i);
        at = previous[i];
    }
    indices.reverse();
    assert!(indices.len() > 63);
    for &i in &indices {
        obj.ensure_page(i as u64 * 4096).unwrap();
    }
    assert_eq!(obj.allocated_pages(), indices.len() as u64);
    obj.resize(8192 * 4096).unwrap();
    assert_eq!(
        obj.allocated_pages(),
        indices.iter().filter(|i| **i < 8192).count() as u64
    );
}

#[test]
fn tmpfile_publication_links_seek_and_io_use_the_same_object() {
    use syscall::SyscallResult::{Err as Failure, Ok as Success};
    let _lock = kernel_fixture();
    let tmp = fd_number(open_path(
        "/dev/shm",
        2 | 0x400000 | syscall::fs::O_DIRECTORY,
        0o600,
        None,
    ));
    let file = ipc_file(tmp);
    let mut stat = syscall::fs::Stat::zeroed();
    file.fill_stat(&mut stat);
    assert_eq!(stat.st_nlink, 0);
    assert_eq!(file.write(b"initialized", false), Ok(11));
    assert_eq!(
        open_path("/dev/shm/published", 2, 0, None),
        Some(Failure(2))
    );
    assert_eq!(object::link_fd(tmp, "/dev/shm/published"), Some(Success(0)));
    assert_eq!(
        object::link_fd(tmp, "/dev/shm/published"),
        Some(Failure(17))
    );
    file.fill_stat(&mut stat);
    assert_eq!(stat.st_nlink, 1);
    assert_eq!(
        object::link_path("/dev/shm/published", "/dev/shm/alias"),
        Some(Success(0))
    );
    file.fill_stat(&mut stat);
    assert_eq!(stat.st_nlink, 2);
    assert_eq!(
        object::rename_path("/dev/shm/alias", "/dev/shm/renamed", false),
        Some(Success(0))
    );
    assert_eq!(file.seek(0, 0), Ok(0));
    let mut bytes = [0; 11];
    assert_eq!(file.read(bytes.as_mut_ptr() as u64, 11), Ok(11));
    assert_eq!(&bytes, b"initialized");
    assert_eq!(file.seek(4096, 0), Ok(4096));
    assert_eq!(file.write(b"x", false), Ok(1));
    assert_eq!(file.seek(11, 0), Ok(11));
    let mut hole = [1u8; 16];
    file.read(hole.as_mut_ptr() as u64, 16).unwrap();
    assert_eq!(hole, [0; 16]);
    let dir = ipc_file(fd_number(open_path(
        "/dev/shm",
        syscall::fs::O_DIRECTORY,
        0,
        None,
    )));
    assert_eq!(dir.seek(0, 0), Ok(0));
    assert_eq!(dir.seek(0, 2), Err(22));
    object::unlink_path("/dev/shm/published");
    object::unlink_path("/dev/shm/renamed");
    file.fill_stat(&mut stat);
    assert_eq!(stat.st_nlink, 0);
}

#[test]
fn shrinking_above_lowered_fsize_limit_and_offset_overflow() {
    use memory::vma::{MmapFlags, Protection};
    let _lock = kernel_fixture();
    let fd = fd_number(open_path("/dev/shm/limit-shrink", 0xc2, 0o600, None));
    let file = ipc_file(fd);
    file.truncate(8192).unwrap();
    FSIZE_LIMIT.with(|f| f.set(1));
    FSIZE_SIGNAL.with(|f| f.set(false));
    assert_eq!(file.truncate(4096), Ok(()));
    assert!(!FSIZE_SIGNAL.with(|f| f.get()));
    FSIZE_LIMIT.with(|f| f.set(u64::MAX));
    assert_eq!(
        mmap_fd(
            fd,
            0,
            4096,
            Protection::READ,
            MmapFlags::SHARED,
            u64::MAX & !4095
        ),
        Some(syscall::SyscallResult::Err(75))
    );
    object::unlink_path("/dev/shm/limit-shrink");
}

#[test]
fn bounded_write_snapshots_roundtrip_and_append_at_the_shared_end() {
    let _lock = kernel_fixture();
    let path = "/dev/shm/bounded-write";
    let file = ipc_file(fd_number(open_path(path, 0xc2, 0o600, None)));
    let other = ipc_file(fd_number(open_path(path, 2, 0, None)));
    let request = 50_401_280;
    assert_eq!(file.write_buffer_size(request), 64 * 1024);
    assert_eq!(file.write_buffer_size(37), 37);
    let directory = ipc_file(fd_number(open_path(
        "/dev/shm", syscall::fs::O_DIRECTORY, 0, None,
    )));
    assert_eq!(directory.write_buffer_size(request), request);

    let bytes: Vec<u8> = (0..(3 * 64 * 1024 + 37)).map(|n| (n % 251) as u8).collect();
    let mut done = 0;
    while done < bytes.len() {
        let size = file.write_buffer_size(bytes.len() - done);
        let written = file.write(&bytes[done..done + size], false).unwrap() as usize;
        assert_eq!(written, size);
        done += written;
    }
    // A distinct description with a stale offset must append after the prefix.
    assert_eq!(other.write(b"tail", true), Ok(4));
    assert_eq!(other.seek(0, 1), Ok(bytes.len() as u64 + 4));
    file.seek(0, 0).unwrap();
    let mut actual = vec![0; bytes.len() + 4];
    let mut done = 0;
    while done < actual.len() {
        let n = file.read(actual[done..].as_mut_ptr() as u64, actual.len() - done).unwrap() as usize;
        assert!(n > 0);
        done += n;
    }
    assert_eq!(&actual[..bytes.len()], &bytes);
    assert_eq!(&actual[bytes.len()..], b"tail");
    object::unlink_path(path);
}

#[test]
fn appends_from_distinct_descriptions_are_serialized() {
    let _lock = kernel_fixture();
    let path = "/dev/shm/append-serialization";
    let a = ipc_file(fd_number(open_path(path, 0xc2, 0o600, None)));
    let b = ipc_file(fd_number(open_path(path, 2, 0, None)));
    std::thread::scope(|scope| {
        for (file, byte) in [(a.clone(), b'a'), (b, b'b')] {
            scope.spawn(move || {
                for _ in 0..1000 {
                    assert_eq!(file.write(&[byte], true), Ok(1));
                }
            });
        }
    });
    let mut st = syscall::fs::Stat::zeroed();
    a.fill_stat(&mut st);
    assert_eq!(st.st_size, 2000);
    a.seek(0, 0).unwrap();
    let mut bytes = [0u8; 2000];
    assert_eq!(a.read(bytes.as_mut_ptr() as u64, bytes.len()), Ok(2000));
    assert_eq!(bytes.iter().filter(|b| **b == b'a').count(), 1000);
    assert_eq!(bytes.iter().filter(|b| **b == b'b').count(), 1000);
    object::unlink_path(path);
}

#[test]
fn validated_shared_mappings_recognize_legacy_hints_and_refuse_file_growth() {
    use memory::vma::{MmapFlags, Protection};
    let _lock = kernel_fixture();
    let fd = fd_number(open_path("/dev/shm/map-flags", 0xc2, 0o600, None));
    ipc_file(fd).truncate(4096).unwrap();
    for hint in [0x800, 0x1000, 0x10000, 0x20000] {
        assert!(matches!(
            mmap_fd(
                fd,
                0,
                4096,
                Protection::READ,
                MmapFlags::from_bits_truncate(3 | hint),
                0
            ),
            Some(syscall::SyscallResult::Ok(_))
        ));
    }
    assert_eq!(
        mmap_fd(
            fd,
            0,
            4096,
            Protection::READ,
            MmapFlags::from_bits_truncate(3 | 0x100),
            0
        ),
        Some(syscall::SyscallResult::Err(22))
    );
    assert_eq!(
        mmap_fd(
            fd,
            0,
            4096,
            Protection::READ,
            MmapFlags::from_bits_truncate(3 | 0x80000),
            0
        ),
        Some(syscall::SyscallResult::Err(95))
    );
    let mapped = match mmap_fd(
        fd,
        0,
        4096,
        Protection::READ,
        MmapFlags::from_bits_truncate(3 | 0x2000),
        0,
    ) {
        Some(syscall::SyscallResult::Ok(a)) => a,
        r => panic!("{r:?}"),
    };
    let space = row_space(1);
    let guard = space.tables();
    assert!(guard
        .table
        .as_deref()
        .unwrap()
        .translate(memory::Addr::new(mapped))
        .is_some());
    drop(guard);
    object::unlink_path("/dev/shm/map-flags");
}

#[test]
fn protection_replacement_preserves_activity_and_split_counts_vm_opens() {
    use memory::{
        vma::{MmapFlags, Protection, Vma},
        Addr,
    };
    let _lock = kernel_fixture();
    let obj = object::ShmObject::new(3 * 4096, 0o600, Kuid::stored(0), Kgid::stored(0)).unwrap();
    ACTIVITY_TIME.with(|t| t.set(100));
    let mut original = Vma::new(
        Addr::new(0x100000),
        crate::memory::vma::RangeEnd::new(0x103000),
        Protection::READ,
        MmapFlags::SHARED,
    );
    original.shm = Some(object::ShmMapping::new(&obj));
    ACTIVITY_TIME.with(|t| t.set(101));
    let whole = original.replacement_piece(original.start, original.end);
    drop(original);
    assert_eq!(obj.attachments(), 1);
    assert_eq!(obj.activity(), (100, 0, 77));
    let mut original = whole;
    let prefix = original.piece(Addr::new(0x100000), crate::memory::vma::RangeEnd::new(0x101000));
    let suffix = original.piece(Addr::new(0x102000), crate::memory::vma::RangeEnd::new(0x103000));
    let middle = original.replacement_piece(Addr::new(0x101000), crate::memory::vma::RangeEnd::new(0x102000));
    assert_eq!(obj.attachments(), 3);
    drop(original);
    assert_eq!(obj.attachments(), 3);
    assert_eq!(obj.activity(), (101, 0, 77));
    ACTIVITY_TIME.with(|t| t.set(102));
    drop(prefix);
    assert_eq!(obj.attachments(), 2);
    assert_eq!(obj.activity(), (101, 102, 77));
    drop(middle);
    drop(suffix);
    assert_eq!(obj.attachments(), 0);
}

#[test]
fn shared_memory_write_oom_preserves_eof_and_reports_only_committed_bytes() {
    use syscall::SyscallResult::Ok as Success;
    let _fixture = kernel_fixture();
    let path = "/dev/shm/oom-write";
    let fd = fd_number(open_path(path, 0o302, 0o600, None));
    let file = ipc_file(fd);
    assert_eq!(object::unlink_path(path), Some(Success(0)));
    let mut stat = syscall::fs::Stat::zeroed();

    // write(2) names no room for the data ENOSPC and lists no ENOMEM.
    FAIL_PAGE.with(|fail| fail.set(true));
    assert_eq!(file.write(b"x", false), Err(28));
    file.fill_stat(&mut stat);
    assert_eq!(stat.st_size, 0);
    assert_eq!(file.seek(0, 1), Ok(0));

    for n in 0..2 {
        let frame = memory::frame_allocator::allocate_frame();
        PREPARED_FRAMES.set(Some(vec![frame]));
        let (result, injected) = fail_alloc::fail_nth(n, || file.write(b"x", false));
        assert!(injected);
        assert_eq!(result, Err(28));
        assert!(!memory::frame_allocator::is_allocated(frame));
        file.fill_stat(&mut stat);
        assert_eq!(stat.st_size, 0);
        assert_eq!(file.seek(0, 1), Ok(0));
    }

    file.truncate(4096).unwrap();
    assert_eq!(file.write(b"x", false), Ok(1));
    assert_eq!(file.seek(4095, 0), Ok(4095));
    FAIL_PAGE.with(|fail| fail.set(true));
    assert_eq!(file.write(b"yz", false), Ok(1));
    file.fill_stat(&mut stat);
    assert_eq!(stat.st_size, 4096);
    assert_eq!(file.seek(0, 1), Ok(4096));
    assert_eq!(file.write(b"z", false), Ok(1));
    file.fill_stat(&mut stat);
    assert_eq!(stat.st_size, 4097);
}

/// getdents(2) lists no ENOMEM, so listing /dev/shm must not allocate: with
/// the first allocation refused it still returns the records `.`, `..`
/// and the object it created, and no allocation was attempted.
#[test]
fn shared_memory_directory_listing_allocates_nothing() {
    use syscall::SyscallResult::Ok as Success;
    let _fixture = kernel_fixture();
    let path = "/dev/shm/listed-without-memory";
    fd_number(open_path(path, 0o302, 0o600, None));
    let directory = fd_number(open_path("/dev/shm", syscall::fs::O_DIRECTORY, 0, None));
    let dir = ipc_file(directory);
    // The host's stand-in for IrqSafeMutex allocates on its first lock; the
    // kernel's does not. Take the description's cookie lock once first.
    assert_eq!(dir.seek(0, 0), Ok(0));
    let mut bytes = [0u8; 4096];
    let (listed, injected) =
        fail_alloc::fail_nth(0, || dir.getdents(bytes.as_mut_ptr() as u64, bytes.len()));
    assert!(!injected, "getdents allocated and returned {listed:?}");
    let records = &bytes[..listed.unwrap() as usize];
    let has = |name: &[u8]| records.windows(name.len()).any(|w| w == name);
    assert!(has(b".\0") && has(b"..\0") && has(b"listed-without-memory\0"), "{records:?}");
    let (end, injected) =
        fail_alloc::fail_nth(0, || dir.getdents(bytes.as_mut_ptr() as u64, bytes.len()));
    assert!(!injected);
    assert_eq!(end, Ok(0));
    assert_eq!(object::unlink_path(path), Some(Success(0)));
}

#[test]
fn shared_object_creation_reports_enomem_before_acquiring_backing() {
    let (obj, injected) = fail_alloc::fail_nth(0, || object::ShmObject::new(4096, 0o600, Kuid::stored(0), Kgid::stored(0)));
    assert!(injected);
    assert_eq!(obj.err(), Some(12));
    assert_eq!(object::ShmObject::new(4096, 0o600, Kuid::stored(0), Kgid::stored(0)).unwrap().size(), 4096);
}

/// shmctl(2) SHM_LOCK: a user locks its own segments, up to RLIMIT_MEMLOCK
/// over all of them; IPC_STAT's mode shows the lock.
#[test]
fn shm_lock_is_the_owners_and_counts_against_memlock() {
    use syscall::SyscallResult::{Err as Failed, Ok as Success};
    use sysv::state::{IPC_PRIVATE, IPC_RMID, SHM_LOCK, SHM_LOCKED, SHM_UNLOCK};
    let _fixture = kernel_fixture();
    let made = |uid: u32| {
        sysv::EUID.set(uid);
        match sysv::shm::sys_shmget(IPC_PRIVATE, 8192, 0o600) {
            Success(id) => id as i32,
            refused => panic!("{refused:?}"),
        }
    };
    let locked = |id: i32| sysv::shm::SYSV_SHM.lock().get(id).unwrap().perm.mode & SHM_LOCKED != 0;
    let other = made(7);
    let (a, b) = (made(1000), made(1000));

    assert_eq!(sysv::shm::sys_shmctl(a, SHM_LOCK, 0), Failed(1), "a limit of 0");
    sysv::LOCK_LIMIT.set(12288);
    assert_eq!(sysv::shm::sys_shmctl(other, SHM_LOCK, 0), Failed(1), "another user's segment");
    assert_eq!(sysv::shm::sys_shmctl(a, SHM_LOCK, 0), Success(0));
    assert_eq!(sysv::shm::sys_shmctl(a, SHM_LOCK, 0), Success(0), "locked already");
    assert_eq!(sysv::shm::sys_shmctl(b, SHM_LOCK, 0), Failed(12), "four pages past a limit of three");
    assert!(locked(a) && !locked(b));
    assert_eq!(sysv::shm::sys_shmctl(a, SHM_UNLOCK, 0), Success(0));
    assert_eq!(sysv::shm::sys_shmctl(b, SHM_LOCK, 0), Success(0));
    assert!(!locked(a) && locked(b));

    sysv::EUID.set(0);
    sysv::LOCK_LIMIT.set(0);
    assert_eq!(sysv::shm::sys_shmctl(other, SHM_LOCK, 0), Success(0), "root has no limit");
    for id in [other, a, b] {
        assert_eq!(sysv::shm::sys_shmctl(id, IPC_RMID, 0), Success(0));
    }
}

/// shmdt(2) detaches the whole segment or reports the failure: when one of
/// the attachment's VMAs cannot be unmapped, the call fails with what munmap
/// gave, and a retry detaches what is left.
#[test]
fn shmdt_reports_a_refused_unmap_and_a_retry_detaches_the_rest() {
    use memory::{vma::Protection, Addr};
    use syscall::SyscallResult::{Err as Failed, Ok as Success};
    let _fixture = kernel_fixture();
    let obj = object::ShmObject::new(8192, 0o600, Kuid::stored(0), Kgid::stored(0)).unwrap();
    let base = object::map_object(&obj, 0, 8192, Protection::READ, false).unwrap();
    {
        // Two VMAs, as an mprotect of its second page leaves the attachment.
        let space = row_space(1);
        let mut p = space.write();
        let prefix = p.vmas[0].piece(Addr::new(base), crate::memory::vma::RangeEnd::new(base + 4096));
        let suffix = p.vmas[0].piece(Addr::new(base + 4096), crate::memory::vma::RangeEnd::new(base + 8192));
        p.vmas[0] = prefix;
        p.vmas.push(suffix);
    }
    assert_eq!(obj.attachments(), 2);
    REFUSE_MUNMAP.set(Some(1));
    assert_eq!(sysv::shm::sys_shmdt(base), Failed(12));
    assert_eq!(obj.attachments(), 1);
    assert_eq!(sysv::shm::sys_shmdt(base), Success(0));
    assert_eq!(obj.attachments(), 0);
}

/// shmop(2) SHM_REMAP: an attachment replaces what was mapped in its range,
/// here the first of two pages of an earlier one at the same address. Each
/// shmdt there detaches one attachment, the latest first, even when both are
/// of one segment, and an address no shmat returned is EINVAL.
#[test]
fn shmdt_takes_the_latest_of_two_attachments_at_one_address() {
    use memory::{vma::Protection, Addr};
    use std::sync::Arc;
    use syscall::SyscallResult::{Err as Failed, Ok as Success};
    use sysv::shm::sys_shmdt;
    let _fixture = kernel_fixture();
    let first = object::ShmObject::new(8192, 0o600, Kuid::stored(0), Kgid::stored(0)).unwrap();
    for second in [object::ShmObject::new(4096, 0o600, Kuid::stored(0), Kgid::stored(0)).unwrap(), first.clone()] {
        let base = object::map_object(&first, 0, 8192, Protection::READ, false).unwrap();
        {
            // The fixture's munmap splits nothing, so the first attachment is split here.
            let space = row_space(1);
            let mut p = space.write();
            let suffix = p.vmas[0].piece(Addr::new(base + 4096), crate::memory::vma::RangeEnd::new(base + 8192));
            let prefix = p.vmas[0].replacement_piece(Addr::new(base), crate::memory::vma::RangeEnd::new(base + 4096));
            p.vmas[0] = prefix;
            p.vmas.push(suffix);
        }
        assert_eq!(object::map_object(&second, base, 4096, Protection::READ, true), Ok(base));
        let mapped = || {
            let space = row_space(1);
            let p = space.read();
            let mut starts: Vec<u64> = p.vmas.iter().map(|vma| vma.start.as_u64() - base).collect();
            starts.sort();
            starts
        };
        assert_eq!(mapped(), [0, 4096]);
        assert_eq!(sys_shmdt(base + 4096), Failed(22));
        assert_eq!(sys_shmdt(base + 1), Failed(22));
        assert_eq!(sys_shmdt(base), Success(0));
        assert_eq!(mapped(), [4096]);
        assert!(Arc::ptr_eq(&attached(base).unwrap(), &first));
        assert_eq!(sys_shmdt(base), Success(0));
        assert_eq!(mapped(), [0u64; 0]);
        assert_eq!(sys_shmdt(base), Failed(22));
        assert_eq!((first.attachments(), second.attachments()), (0, 0));
    }
}

/// shmget(2) IPC_EXCL: of two calls that find a key absent, one makes the
/// segment and the other fails with EEXIST. Without IPC_EXCL the later call
/// gets the segment the first made, if it may and if that is large enough.
#[test]
fn a_shmget_that_lost_the_race_for_its_key_answers_as_the_later_call() {
    use syscall::SyscallResult::{Err as Failed, Ok as Success};
    use sysv::{shm::sys_shmget, state::{IPC_CREAT, IPC_EXCL, IPC_RMID}};
    let _fixture = kernel_fixture();
    // The other call, whole, between this one's allocation and its insertion.
    let race = |key: i32, size: u64, flags: u32| {
        let made = std::rc::Rc::new(std::cell::Cell::new(-1));
        let other = made.clone();
        sysv::BEFORE_NOW.set(Some(Box::new(move || match sys_shmget(key, 4096, IPC_CREAT | IPC_EXCL | 0o600) {
            Success(id) => other.set(id as i32),
            refused => panic!("{refused:?}"),
        })));
        (sys_shmget(key, size, flags | 0o600), made.get())
    };
    let (excluded, first) = race(77, 4096, IPC_CREAT | IPC_EXCL);
    assert_eq!(excluded, Failed(17));
    let (shared, second) = race(78, 4096, IPC_CREAT);
    assert_eq!(shared, Success(second as u64));
    let (larger, third) = race(79, 8192, IPC_CREAT);
    assert_eq!(larger, Failed(22));
    for id in [first, second, third] {
        assert_eq!(sysv::shm::sys_shmctl(id, IPC_RMID, 0), Success(0));
    }
}

/// shmctl(2) IPC_RMID: a segment goes after its last detach. One marked while
/// a shmat that found it has yet to map it stays until that attachment ends.
#[test]
fn a_segment_removed_during_a_shmat_keeps_its_identifier_until_the_detach() {
    use syscall::SyscallResult::{Err as Failed, Ok as Success};
    use sysv::{shm::*, state::{IPC_PRIVATE, IPC_RMID, SHM_DEST}};
    let _fixture = kernel_fixture();
    let Success(id) = sys_shmget(IPC_PRIVATE, 4096, 0o600) else { panic!("shmget") };
    let id = id as i32;
    kernel_support::address_space::BEFORE_CURRENT.set(Some(Box::new(move || {
        assert_eq!(sys_shmctl(id, IPC_RMID, 0), Success(0));
    })));
    let Success(at) = sys_shmat(id, 0, 0) else { panic!("shmat") };
    let marked = |id| SYSV_SHM.lock().get(id).map(|entry| entry.perm.mode & SHM_DEST != 0);
    assert_eq!(marked(id), Some(true));
    assert_eq!(sys_shmdt(at), Success(0));
    assert_eq!(sys_shmat(id, 0, 0), Failed(22));
}

/// shmget gives back the slots of every removed segment that nothing maps any
/// more. With each slot of the table such a one, that is one pass over it, not
/// a pass for each, while interrupts are masked.
#[test]
fn removed_segments_give_their_slots_back_in_one_pass() {
    use syscall::SyscallResult::{Err as Failed, Ok as Success};
    use sysv::{shm::*, state::{IPC_PRIVATE, IPC_RMID, SHMMNI}};
    let _fixture = kernel_fixture();
    let get = || match sys_shmget(IPC_PRIVATE, 4096, 0o600) {
        Success(id) => Ok(id as i32),
        Failed(e) => Err(e),
    };
    let held = SYSV_SHM.lock().in_use();
    let attached: Vec<u64> = (held..SHMMNI)
        .map(|_| {
            let id = get().unwrap();
            let Success(at) = sys_shmat(id, 0, 0) else { panic!("shmat") };
            assert_eq!(sys_shmctl(id, IPC_RMID, 0), Success(0));
            at
        })
        .collect();
    assert_eq!(get(), Err(28));
    for at in attached {
        assert_eq!(sys_shmdt(at), Success(0));
    }
    let mut made = Err(0);
    let masked = masked::longest(|| made = get());
    assert_eq!(SYSV_SHM.lock().in_use(), held + 1);
    assert_eq!(sys_shmctl(made.unwrap(), IPC_RMID, 0), Success(0));
    assert!(masked < std::time::Duration::from_millis(10), "masked for {masked:?}");
}

/// A walk of the names of /dev/shm, which nothing caps, masks no interrupts:
/// neither a listing from past the last of them nor a lookup of the last.
#[test]
fn many_shared_memory_names_mask_no_interrupts() {
    use syscall::SyscallResult::Ok as Success;
    let _fixture = kernel_fixture();
    let paths: Vec<String> = (0..10_000).map(|n| format!("/dev/shm/many-{n}")).collect();
    for path in &paths {
        fd_number(open_path(path, 0xc2, 0o600, None));
    }
    let directory = fd_number(open_path("/dev/shm", syscall::fs::O_DIRECTORY, 0, None));
    let dir = ipc_file(directory);
    dir.seek(i64::MAX, 0).unwrap();
    let mut bytes = [0u8; 512];
    let masked = masked::longest(|| {
        assert_eq!(dir.getdents(bytes.as_mut_ptr() as u64, bytes.len()), Ok(0));
        assert!(object::stat_path(paths.last().unwrap(), &mut syscall::fs::Stat::zeroed()).unwrap().is_ok());
    });
    for path in &paths {
        assert_eq!(object::unlink_path(path), Some(Success(0)));
    }
    assert!(masked < std::time::Duration::from_micros(20), "masked for {masked:?}");
}

/// One semop operation as struct sembuf: sem_num 0, `op`, `flg`.
fn sembuf(op: i16, flg: i16) -> [u8; 6] {
    let mut b = [0u8; 6];
    b[2..4].copy_from_slice(&op.to_ne_bytes());
    b[4..6].copy_from_slice(&flg.to_ne_bytes());
    b
}
const SEM_UNDO: i16 = 0x1000;
const IPC_NOWAIT: i16 = 0o4000;

/// A private set of one semaphore, made by row 1.
fn private_semaphore() -> i32 {
    match sysv::sem::sys_semget(0, 1, 0o1600) {
        syscall::SyscallResult::Ok(id) => id as i32,
        other => panic!("{other:?}"),
    }
}

/// A SEM_UNDO operation that does not apply leaves no undo record. Exit
/// applies each record a list holds, which sets sem_otime and wakes the
/// set's sleepers, though the call changed no semaphore value.
#[test]
fn a_sem_undo_operation_that_does_not_apply_leaves_no_undo_record() {
    use syscall::SyscallResult::{Err as Failed, Ok as Success};
    let _fixture = kernel_fixture();
    let id = private_semaphore();
    let record = || {
        let mut table = sysv::sem::SYSV_SEM.lock();
        let list = table.undo.join(1).unwrap();
        let held = table.undo.take(list);
        held
    };
    // Taking from 0 would wait: EAGAIN with IPC_NOWAIT, and without it a
    // sleep that a signal ends.
    let take = sembuf(-1, SEM_UNDO | IPC_NOWAIT);
    assert_eq!(sysv::sem::sys_semtimedop(id, take.as_ptr() as u64, 1, 0), Failed(11));
    assert_eq!(record(), None);
    let take = sembuf(-1, SEM_UNDO);
    assert_eq!(sysv::sem::sys_semtimedop(id, take.as_ptr() as u64, 1, 0), Failed(4));
    assert_eq!(record(), None);
    // One that applies keeps its record.
    let give = sembuf(1, SEM_UNDO);
    assert_eq!(sysv::sem::sys_semtimedop(id, give.as_ptr() as u64, 1, 0), Success(0));
    assert_eq!(record(), Some((id, vec![-1])));
    let _ = sysv::sem::SYSV_SEM.lock().undo.leave(1);
    assert_eq!(sysv::sem::sys_semctl(id, 0, 0, 0), Success(0));
}

/// A semop that must sleep is counted in GETNCNT only once its place on the
/// set's queue is assured. When the queue cannot grow the call fails with
/// ENOMEM, and no reader saw it counted on the way.
#[test]
fn a_semop_refused_its_place_on_the_queue_is_never_counted() {
    use syscall::SyscallResult::{Err as Failed, Ok as Success};
    let _fixture = kernel_fixture();
    let id = private_semaphore();
    let take = sembuf(-1, 0);
    sysv::WATCHED.set(Some((id, 0)));
    sysv::REFUSE_SLEEPER_ROOM.set(true);
    assert_eq!(sysv::sem::sys_semtimedop(id, take.as_ptr() as u64, 1, 0), Failed(12));
    let seen = sysv::SEEN_NCNT.take();
    assert!(!seen.is_empty());
    assert_eq!(seen.iter().max(), Some(&0), "GETNCNT read on the way: {seen:?}");
    // With room, the call sleeps counted until a signal ends the sleep.
    sysv::REFUSE_SLEEPER_ROOM.set(false);
    assert_eq!(sysv::sem::sys_semtimedop(id, take.as_ptr() as u64, 1, 0), Failed(4));
    assert_eq!(sysv::SEEN_NCNT.take().last(), Some(&1));
    assert_eq!(sysv::sem::SYSV_SEM.lock().ids.get(id).unwrap().obj.set.counts(0), (0, 0));
    assert_eq!(sysv::sem::sys_semctl(id, 0, 0, 0), Success(0));
}

/// The bytes of `file` from `at` on.
fn bytes_at(file: &dyn ipc::object::IpcFile, at: u64, count: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    while bytes.len() < count {
        let before = bytes.len();
        file.read_at(count - before, at + before as u64, false, &mut |piece| {
            bytes.extend_from_slice(piece);
            Ok(())
        })
        .unwrap();
        if bytes.len() == before { break; }
    }
    bytes
}

/// write(2): what one call appends is not mixed with another's, also when it is
/// longer than the pieces that the kernel copies it in.
#[test]
fn large_appends_of_two_threads_stay_whole() {
    use ipc::object::WriteAt;
    const RECORD: usize = 300_000;
    let _lock = kernel_fixture();
    let path = "/dev/shm/appends-stay-whole";
    let first = ipc_file(fd_number(open_path(path, 0xc2, 0o600, None)));
    let second = ipc_file(fd_number(open_path(path, 2, 0, None)));
    let begin = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for (byte, file) in [(b'a', &first), (b'b', &second)] {
            let begin = &begin;
            scope.spawn(move || {
                for _ in 0..8 {
                    begin.wait();
                    let written = file.write_whole(RECORD, WriteAt::End, &mut |range| {
                        std::thread::yield_now();
                        Ok(vec![byte; range.len()])
                    });
                    assert_eq!(written, Ok(RECORD as u64));
                }
            });
        }
    });
    let bytes = bytes_at(&*first, 0, 17 * RECORD);
    assert_eq!(bytes.len(), 16 * RECORD);
    assert!(bytes.chunks(RECORD).all(|record| record.iter().all(|&byte| byte == record[0])));
    object::unlink_path(path);
}

/// One open description has one position: two threads that read it, or that write
/// at it, never get the same bytes, however long their calls are.
#[test]
fn two_threads_at_one_position_never_meet() {
    use ipc::object::WriteAt;
    const PART: usize = 200_000;
    let _lock = kernel_fixture();
    let path = "/dev/shm/one-position";
    let file = ipc_file(fd_number(open_path(path, 0xc2, 0o600, None)));
    let begin = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for byte in [b'a', b'b'] {
            let (begin, file) = (&begin, &file);
            scope.spawn(move || {
                for _ in 0..8 {
                    begin.wait();
                    let mut gather = |range: std::ops::Range<usize>| {
                        std::thread::yield_now();
                        Ok(vec![byte; range.len()])
                    };
                    assert_eq!(file.write_whole(PART, WriteAt::Position, &mut gather), Ok(PART as u64));
                }
            });
        }
    });
    let bytes = bytes_at(&*file, 0, 17 * PART);
    assert_eq!(bytes.len(), 16 * PART);
    assert_eq!(bytes.iter().filter(|&&byte| byte == b'a').count(), 8 * PART);
    // Each four bytes hold their own offset, so that a piece says where it was.
    let offsets: Vec<u8> = (0..4 * PART as u32).flat_map(|at| (at * 4).to_le_bytes()).collect();
    assert_eq!(file.write_whole(offsets.len(), WriteAt::Offset(0), &mut |range| Ok(offsets[range].to_vec())), Ok(offsets.len() as u64));
    file.seek(0, 0).unwrap();
    let read = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| loop {
                let mut mine = vec![0; PART];
                let count = file.read_whole(PART, &mut |done, piece| {
                    std::thread::yield_now();
                    mine[done..done + piece.len()].copy_from_slice(piece);
                    piece.len()
                }).unwrap() as usize;
                if count == 0 { break; }
                mine.truncate(count);
                read.lock().unwrap().push(mine);
            });
        }
    });
    let mut read = read.into_inner().unwrap();
    read.retain(|part| part.len() == PART);
    read.sort_by_key(|part| u32::from_le_bytes(part[..4].try_into().unwrap()));
    let head = 16 * PART;
    assert!(read.concat()[..head] == offsets[..head]);
    object::unlink_path(path);
}

/// fallocate(2), FALLOC_FL_PUNCH_HOLE over nearly all of a file of 2^62 bytes takes
/// a step for each page that is there, and clears just the range.
#[test]
fn a_hole_costs_by_the_pages_and_not_by_the_length() {
    const PUNCH: u32 = 3;
    const PAGE: u64 = 4096;
    let _lock = kernel_fixture();
    let path = "/dev/shm/a-large-hole";
    let file = ipc_file(fd_number(open_path(path, 0xc2, 0o600, None)));
    file.truncate(1 << 62).unwrap();
    // Page indices on both sides of many branches of the tree.
    let mut pages: Vec<u64> = (0..50).flat_map(|bit| [(1u64 << bit) - 1, 1 << bit, (1 << bit) + 5]).collect();
    pages.sort_unstable();
    pages.dedup();
    let edges = [1, 6, 8, 100, (1 << 20) - 1, 1 << 20, (1 << 33) + 5, (1 << 40) + 6, (1 << 50) - 1];
    for &from in &edges {
        for &to in edges.iter().filter(|&&to| to >= from) {
            for &page in &pages {
                assert_eq!(file.write_at(page * PAGE, &[7; PAGE as usize]), Ok(PAGE));
            }
            // From the middle of one page to the middle of another.
            let (offset, end) = (from * PAGE + 100, to * PAGE + 200);
            file.allocate(PUNCH, offset, end).unwrap();
            for &page in &pages {
                let bytes = bytes_at(&*file, page * PAGE, PAGE as usize);
                let there = |at: u64| if (offset..end).contains(&(page * PAGE + at)) { 0 } else { 7 };
                assert!(bytes.iter().zip(0..).all(|(&byte, at)| byte == there(at)), "{from} {to} {page}");
            }
        }
    }
    object::unlink_path(path);
}
