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

/// The names a disk gives itself, blank where it gives none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Names {
    vendor: [u8; 8],
    model: [u8; 40],
}

impl Names {
    pub fn new(vendor: &[u8], model: &[u8]) -> Self {
        fn text<const N: usize>(from: &[u8]) -> [u8; N] {
            let mut to = [b' '; N];
            for (to, &from) in to.iter_mut().zip(from) {
                if (b' '..=b'~').contains(&from) {
                    *to = from;
                }
            }
            to
        }
        Self { vendor: text(vendor), model: text(model) }
    }

    /// The model as ATA gives it (ACS-3, IDENTIFY DEVICE words 27 to 46): the first
    /// of two characters is the upper byte of a word.
    pub fn ata(words: &[u8; 40]) -> Self {
        let mut model = *words;
        for pair in model.chunks_exact_mut(2) {
            pair.swap(0, 1);
        }
        Self::new(b"", &model)
    }

    pub fn vendor(&self) -> &str {
        shown(&self.vendor)
    }

    pub fn model(&self) -> &str {
        shown(&self.model)
    }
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
        assert_eq!(Names::ata(&words).model(), "Fast Disk");
        let names = Names::new(b"Acme\0\xff  ", b"  Disk 1 ");
        assert_eq!((names.vendor(), names.model()), ("Acme", "Disk 1"));
        assert_eq!(Names::new(b"", &[0; 40]).model(), "");
    }
}
