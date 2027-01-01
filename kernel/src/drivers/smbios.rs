//! The firmware's tables about the machine (DMTF DSP0134), which `/sys/class/dmi/id` shows. They
//! are read once, when somebody asks.

use crate::fs::procfs::sysfs::DmiTable;
use alloc::{boxed::Box, vec::Vec};
use spin::Once;

/// More than any machine that Breenix runs on has.
const MOST: usize = 1 << 20;

static TABLE: Once<Option<DmiTable>> = Once::new();

pub fn table() -> Option<&'static DmiTable> {
    TABLE.call_once(|| DmiTable::new(read()?)).as_ref()
}

fn read() -> Option<Box<[u8]>> {
    #[cfg(target_arch = "x86_64")]
    if let Some(table) = whole(crate::arch_impl::x86_64::acpi::smbios) {
        return Some(table);
    }
    #[cfg(target_arch = "aarch64")]
    if !crate::platform_config::is_qemu() {
        return None;
    }
    // The file in which QEMU gives the tables to the firmware of a guest.
    whole(|copy| crate::drivers::fw_cfg::read_file("etc/smbios/smbios-tables", copy))
}

/// All of what `copy` gives: it copies as much as fits and says how much there is.
fn whole(copy: impl Fn(&mut [u8]) -> usize) -> Option<Box<[u8]>> {
    let size = copy(&mut []);
    if size == 0 || size > MOST {
        return None;
    }
    let mut table = Vec::new();
    table.try_reserve_exact(size).ok()?;
    table.resize(size, 0);
    (copy(&mut table) == size).then(|| table.into_boxed_slice())
}
