//! `/sys`, mounted as sysfs: the tree `sysfs_layout` describes, over the
//! kernel's CPU and RAM state, served through procfs's open, read, and
//! directory machinery as `/dev/bus` is.
use super::sysfs_layout::{self as layout, Facts};
use super::text::{oom, Text};
use alloc::{string::String, vec::Vec};

pub use super::sysfs_layout::{Node, WatchdogFacts, SYSFS_MAGIC};

/// stat(2) `st_dev` for sysfs, beside procfs's 0xffff0004 and the other
/// virtual filesystems' numbers.
pub const DEVICE: u64 = 0xffff_0008;

struct Live;

impl Facts for Live {
    fn cpu_online(&self, cpu: u32) -> bool {
        #[cfg(target_arch = "x86_64")]
        return crate::arch_impl::x86_64::smp::is_cpu_online(cpu as usize);
        #[cfg(target_arch = "aarch64")]
        return crate::arch_impl::aarch64::smp::is_cpu_online(cpu as usize);
    }

    fn cpus_reported(&self) -> u32 {
        #[cfg(target_arch = "x86_64")]
        let reported = crate::arch_impl::x86_64::smp::cpus_present();
        #[cfg(target_arch = "aarch64")]
        let reported = crate::arch_impl::aarch64::smp::reported_cpus().0;
        reported.min(u64::from(self.cpu_max())) as u32
    }

    fn cpu_max(&self) -> u32 {
        #[cfg(target_arch = "x86_64")]
        return crate::task::scheduler::MAX_CPUS as u32;
        #[cfg(target_arch = "aarch64")]
        return crate::arch_impl::aarch64::smp::MAX_CPUS as u32;
    }

    fn ram(&self, each: &mut dyn FnMut(u64, u64, usize)) {
        crate::memory::frame_allocator::ram_pieces(each);
    }

    fn watchdog(&self) -> WatchdogFacts {
        crate::fs::devfs::watchdog::report()
    }
}

/// The node `path` names.
pub fn lookup(path: &str) -> Option<Node> {
    layout::lookup(path, &Live)
}

/// The entry `name` in the directory `dir`.
pub fn child(dir: &str, name: &str) -> Option<Node> {
    lookup(dir)?.child(name, &Live)
}

/// The names in the directory `path`, when `path` is in sysfs.
pub fn list(path: &str) -> Option<Result<Vec<String>, i32>> {
    Some(lookup(path)?.list(&Live))
}

pub fn read(node: Node) -> Result<Vec<u8>, i32> {
    let mut out = Text::default();
    node.read(&Live, &mut out)?;
    Ok(out.finish().into_bytes())
}

/// The mode and owner of the node `path` names: root owns the tree.
pub fn attrs(path: &str) -> Option<crate::fs::attrs::InodeAttrs> {
    lookup(path).map(|node| crate::fs::attrs::InodeAttrs::new(node.mode(), 0, 0))
}

/// The meminfo lines of the empty huge-page pool (K70).
pub(super) fn meminfo(out: &mut Text) -> Result<(), i32> {
    layout::meminfo_hugepages(out).map_err(oom)
}

/// The errno for a MAP_HUGETLB or SHM_HUGETLB request made with `cred`
/// (K70): EPERM without the privilege, else ENOMEM for the empty pool.
pub fn huge_page_refusal(cred: &crate::fs::permissions::Credentials) -> u64 {
    layout::huge_page_refusal(cred.privileged(), cred.in_group(layout::HUGETLB_SHM_GROUP))
}
