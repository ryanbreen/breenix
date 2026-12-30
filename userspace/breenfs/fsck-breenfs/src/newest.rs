//! Whether a mount gives the newest state that is on the disk. The checker looks at the one
//! checkpoint that recovery chooses. This looks at what recovery leaves out: a newer checkpoint
//! that it gives up, and entries of the journal that it cannot follow. As recovery_space, it asks
//! the writer's own code, because the question is what a mount does.
use crate::recovery_space::Image;
use breenfs::format::{decode_superblock_slot, Superblock, BLOCK_SIZE};
use breenfs::journal::{entry_valid, Cursor, Header, ScanEnd, ENTRY_MAGIC};
use breenfs::{block::{BlockDevice, BlockError}, journal_apply, recover};
use std::path::Path;

pub enum Newest {
    Mounted,
    /// The journal's last entry is not whole. A loss of power in the middle of a write leaves that,
    /// and so does damage to an entry that was written: the disk does not say which.
    Cut(String),
    /// Something newer was written in full, and a mount does not give it.
    Lost(String),
}

pub fn look(path: &Path) -> Newest {
    let device = match Image::open(path) {
        Ok(device) => device,
        Err(e) => return Newest::Lost(format!("a mount cannot be tried: {e}")),
    };
    let chosen = match recover::recover(&device, false) {
        Ok(chosen) => chosen,
        Err(e) => return Newest::Lost(format!("a mount is refused ({e:?})")),
    };
    if let Some(given_up) = newest_generation(&device, &chosen).filter(|&newest| newest > chosen.generation) {
        return Newest::Lost(format!(
            "generation {given_up} is the newest and is damaged: a mount gives generation {}",
            chosen.generation
        ));
    }
    // Reads the entries with the data that they point to, and applies them in memory.
    let (end, next) = match journal_apply::replay_view(&device, &chosen) {
        Ok((_, done)) => (done.end, done.next),
        Err(e) => return Newest::Lost(format!("the journal cannot be replayed ({e:?})")),
    };
    match later_entry(&device, &chosen, next) {
        Err(e) => return Newest::Lost(format!("the journal cannot be read ({e:?})")),
        // An entry is written only when the one before it is on the disk.
        Ok(Some(later)) => {
            return Newest::Lost(format!(
                "entry {} of the journal is damaged: a mount leaves it out, and what follows it, up to entry {later}",
                next.seq
            ))
        }
        Ok(None) => {}
    }
    let missing = match end {
        Some(ScanEnd::Checksum) => "is not whole",
        Some(ScanEnd::Data) => "has not all of its data",
        // The scan ends so at a header that does not fit, too, and does not say why.
        Some(ScanEnd::Header) => match broken_entry(&device, &chosen, next) {
            Err(e) => return Newest::Lost(format!("the journal cannot be read ({e:?})")),
            Ok(true) => "is not whole",
            Ok(false) => return Newest::Mounted,
        },
        Some(ScanEnd::Full) | None => return Newest::Mounted,
    };
    Newest::Cut(format!(
        "entry {}, the last of the journal, {missing}: a loss of power cut it short, or it is damaged",
        next.seq
    ))
}

fn newest_generation(device: &Image, chosen: &Superblock) -> Option<u64> {
    let mut block = vec![0; BLOCK_SIZE];
    let slots = (0..2).flat_map(|ring| (0..4).map(move |slot| (ring, slot)));
    slots
        .filter_map(|(ring, slot)| {
            let first = if ring == 0 { 16 } else { chosen.total_blocks - 4 };
            device.read_block(first + u64::from(slot), &mut block).ok()?;
            decode_superblock_slot(&block, device.num_blocks(), ring, slot).ok()
        })
        .map(|superblock| superblock.generation)
        .max()
}

/// The newest whole entry after `next`, where recovery stopped. What an earlier round of the
/// region left there has lower numbers.
fn later_entry(
    device: &Image,
    chosen: &Superblock,
    next: Cursor,
) -> Result<Option<u64>, BlockError> {
    let Some(journal) = chosen.journal() else {
        return Ok(None);
    };
    let mut newest = None;
    let mut block = vec![0; BLOCK_SIZE];
    for at in 0..journal.blocks {
        device.read_block(journal.start + at, &mut block)?;
        let Some(header) = Header::parse(&block).filter(|header| {
            header.uuid == chosen.fs_uuid
                && header.seq > newest.unwrap_or(next.seq)
                && at + u64::from(header.blocks) <= journal.blocks
        }) else {
            continue;
        };
        if whole(device, journal.start + at, &header)? {
            newest = Some(header.seq);
        }
    }
    Ok(newest)
}

/// Whether the entry with this header, at this block, has the bytes that were written.
fn whole(device: &Image, at: u64, header: &Header) -> Result<bool, BlockError> {
    let mut entry = vec![0; header.entry_blocks() as usize * BLOCK_SIZE];
    for (i, part) in entry.chunks_mut(BLOCK_SIZE).enumerate() {
        device.read_block(at + i as u64, part)?;
    }
    Ok(entry_valid(&entry))
}

/// Whether an entry stands where the scan found none that follows. It is at `next`, or at the
/// start of the region if it did not fit there. An entry is what begins as one, and what lacks
/// only that beginning. One of an earlier round, or of the file system before this one, is whole.
fn broken_entry(device: &Image, chosen: &Superblock, next: Cursor) -> Result<bool, BlockError> {
    let Some(journal) = chosen.journal() else {
        return Ok(false);
    };
    let here = next.head % journal.blocks;
    let mut block = vec![0; BLOCK_SIZE];
    for at in [Some(here), (here != 0).then_some(0)].into_iter().flatten() {
        device.read_block(journal.start + at, &mut block)?;
        let begins = block[..8] == ENTRY_MAGIC;
        block[..8].copy_from_slice(&ENTRY_MAGIC);
        let header = Header::parse(&block)
            .filter(|header| at + u64::from(header.entry_blocks()) <= journal.blocks);
        let holds = match &header {
            Some(header) => whole(device, journal.start + at, header)?,
            None => false,
        };
        let follows = match &header {
            Some(header) if holds => header.uuid == chosen.fs_uuid && header.seq >= next.seq,
            _ if !begins => false,
            // At the start of the region is also the oldest entry of this round. That one has a
            // lower number, and it would have fitted at `next`.
            _ if at != here => {
                let seq = u64::from_le_bytes(block[40..48].try_into().unwrap_or_default());
                let blocks = u32::from_le_bytes(block[48..52].try_into().unwrap_or_default());
                seq >= next.seq || u64::from(blocks) > journal.blocks - here
            }
            _ => true,
        };
        if follows {
            return Ok(true);
        }
    }
    Ok(false)
}
