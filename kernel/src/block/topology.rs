//! What a disk says about itself beyond its size and its sectors: how it likes
//! to be written, and its name. blockdev(8), lsblk(8), and the partitioning
//! tools ask for it through a node and in sysfs.
//!
//! The words are those of the published ABI document sysfs-block. A disk that
//! says nothing has physical blocks of the size of its sectors, and no best size.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Topology {
    /// The bytes that the disk writes in one piece (`physical_block_size`).
    pub physical: u32,
    /// The least and the best size of a request, in bytes (`minimum_io_size` and
    /// `optimal_io_size`). 0 is a best size that the disk does not tell.
    pub least: u32,
    pub best: u32,
    /// The first byte of the disk that begins a physical block.
    pub aligned: u32,
}

impl Topology {
    /// Of a disk that tells no more than the size of its sectors.
    pub const fn plain(sector: u32) -> Self {
        Self { physical: sector, least: sector, best: 0, aligned: 0 }
    }

    /// From what a VirtIO disk tells in its logical blocks of `sector` bytes (VirtIO 1.2
    /// section 5.2.4): how many of them a physical block has, as a power of two, the first one
    /// that begins a physical block, and the least and the best size. 0 is a size it does not tell.
    pub fn in_blocks(sector: u32, power: u8, aligned: u8, least: u16, best: u32) -> Self {
        let physical = sector.checked_shl(power.into()).unwrap_or(sector);
        Self {
            physical,
            least: if least == 0 { physical } else { sector.saturating_mul(least.into()) },
            best: sector.saturating_mul(best),
            aligned: sector.saturating_mul(aligned.into()),
        }
    }

    /// From what an ATA disk tells (ACS-3, IDENTIFY DEVICE words 106 and 209): the place of its
    /// first sector in a physical block, counted in sectors.
    pub fn ata(sector: u32, physical: u32, place: u16) -> Self {
        let into = u32::from(place).saturating_mul(sector);
        Self { physical, least: physical, best: 0, aligned: physical.saturating_sub(into) % physical.max(1) }
    }

    /// The bytes from `start`, a byte of the disk, to the next one that begins a
    /// physical block (`alignment_offset`).
    pub fn misalignment(&self, start: u64) -> u32 {
        let block = u64::from(self.physical.max(1));
        ((u64::from(self.aligned) % block + block - start % block) % block) as u32
    }
}

/// What a disk is attached to. Each is a bus that lsblk(8) has a name for (TRAN).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bus {
    Virtio,
    Ata,
    #[cfg_attr(target_arch = "aarch64", allow(dead_code))] // NVMe is driven on x86-64 only.
    Nvme,
}

impl Bus {
    pub fn name(self) -> &'static str {
        match self {
            Self::Virtio => "virtio",
            Self::Ata => "ata",
            Self::Nvme => "nvme",
        }
    }
}

/// What a disk says of itself: its names, blank where it gives none, and whether it turns, if
/// it tells that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct About {
    pub bus: Bus,
    pub turns: Option<bool>,
    vendor: [u8; 8],
    model: [u8; 40],
    revision: [u8; 8],
    serial: [u8; 20],
}

impl About {
    pub fn new(bus: Bus, turns: Option<bool>, vendor: &[u8], model: &[u8], serial: &[u8]) -> Self {
        // A VirtIO disk ends a short serial number with a NUL, and what follows is no text.
        let serial = serial.split(|&byte| byte == 0).next().unwrap_or(b"");
        Self { bus, turns, vendor: text(vendor), model: text(model), revision: [b' '; 8], serial: text(serial) }
    }

    /// As ATA gives them (ACS-3, IDENTIFY DEVICE words 10 to 19, 23 to 26, 27 to 46, and 217):
    /// the first of two characters is the upper byte of a word. Word 217 is 1 for a disk that
    /// does not turn, and from 0x401 to 0xfffe the turns in a minute of one that does. ATA has
    /// no vendor of a disk, and Linux names "ATA" for it.
    pub fn ata(serial: &[u8; 20], revision: &[u8; 8], model: &[u8; 40], rate: u16) -> Self {
        let (mut serial, mut revision, mut model) = (*serial, *revision, *model);
        for pair in [&mut serial[..], &mut revision, &mut model].into_iter().flat_map(|name| name.chunks_exact_mut(2)) {
            pair.swap(0, 1);
        }
        let turns = match rate {
            1 => Some(false),
            0x401..=0xfffe => Some(true),
            _ => None,
        };
        Self { revision: text(&revision), ..Self::new(Bus::Ata, turns, b"ATA", &model, &serial) }
    }

    pub fn vendor(&self) -> &str {
        shown(&self.vendor)
    }

    pub fn model(&self) -> &str {
        shown(&self.model)
    }

    /// Of its firmware
    pub fn revision(&self) -> &str {
        shown(&self.revision)
    }

    pub fn serial(&self) -> &str {
        shown(&self.serial)
    }
}

/// What of `from` can be shown, and blanks for the rest.
fn text<const N: usize>(from: &[u8]) -> [u8; N] {
    let mut to = [b' '; N];
    for (to, &from) in to.iter_mut().zip(from) {
        if (b' '..=b'~').contains(&from) {
            *to = from;
        }
    }
    to
}

fn shown(name: &[u8]) -> &str {
    core::str::from_utf8(name).unwrap_or("").trim()
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Topology {
        fn physical_least(self) -> Self {
            Self { least: self.physical, ..self }
        }
    }

    #[test]
    fn a_place_is_as_far_from_a_physical_block_as_the_next_one_begins() {
        // As Linux shows partitions of a disk with 4096-byte physical blocks.
        let disk = Topology { physical: 4096, ..Topology::plain(512) };
        assert_eq!([0, 63, 129, 256].map(|sector| disk.misalignment(sector * 512)), [0, 512, 3584, 0]);
        // One whose sector 7 is the first of a physical block.
        let shifted = Topology { aligned: 3584, ..disk };
        assert_eq!([0, 63, 64].map(|sector| shifted.misalignment(sector * 512)), [3584, 0, 3584]);
        assert_eq!(Topology::plain(512).misalignment(63 * 512), 0);
        // The same disk as its two kinds tell it: ATA gives the place of sector 0.
        assert_eq!(Topology::ata(512, 4096, 1), shifted.physical_least());
        assert_eq!(Topology::ata(512, 4096, 0), disk.physical_least());
        assert_eq!(Topology::in_blocks(512, 3, 7, 0, 0), shifted.physical_least());
        assert_eq!(Topology::in_blocks(512, 0, 0, 0, 0), Topology::plain(512));
        let striped = Topology { physical: 4096, least: 65536, best: 1 << 20, aligned: 0 };
        assert_eq!(Topology::in_blocks(4096, 0, 0, 16, 256), striped);
    }

    #[test]
    fn a_name_is_the_text_that_the_disk_gives() {
        let mut words = [b' '; 40];
        words[..10].copy_from_slice(b"aFtsD si k");
        let disk = About::ata(b"2143                ", b"CX1VLD76", &words, 1);
        assert_eq!((disk.vendor(), disk.model(), disk.revision()), ("ATA", "Fast Disk", "XCV1DL67"));
        assert_eq!((disk.serial(), disk.turns), ("1234", Some(false)));
        assert_eq!([0, 2, 0x401, 7200, 0xffff].map(|rate| About::ata(&[b' '; 20], &[b' '; 8], &words, rate).turns),
            [None, None, Some(true), Some(true), None]);
        let disk = About::new(Bus::Virtio, None, b"Acme\0\xff  ", b"  Disk 1 ", b"backup\0left over");
        assert_eq!((disk.vendor(), disk.model(), disk.serial()), ("Acme", "Disk 1", "backup"));
        let blank = About::new(Bus::Virtio, None, b"", &[0; 40], &[0; 20]);
        assert_eq!((blank.model(), blank.serial()), ("", ""));
    }
}
