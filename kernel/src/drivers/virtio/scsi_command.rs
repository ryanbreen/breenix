//! The commands a disk of a virtio SCSI host is given, and what its answers
//! mean: the request and response of virtio 1.2 section 5.6.6.1, with the
//! command blocks and sense data of the SCSI Primary Commands (SPC-4) and SCSI
//! Block Commands (SBC-3) standards.
//!
//! Pure computation, so the host tests compile this file as is.

use super::blk_queue::{request_type, MAX_CHAINS, SECTOR_BYTES};
use alloc::vec::Vec;
use core::ops::Range;
use core::sync::atomic::{AtomicBool, Ordering};
use crate::sync::IrqSpinLock;

/// A request as the device reads it: 19 bytes, and the command block.
pub const REQUEST_BYTES: usize = 19 + COMMAND_BYTES;
/// What the device answers: 12 bytes, and the sense data.
pub const ANSWER_BYTES: usize = 12 + SENSE_BYTES;
/// The sizes a device has after a reset (section 5.6.4), which this driver
/// leaves as they are.
pub const COMMAND_BYTES: usize = 32;
pub const SENSE_BYTES: usize = 96;

/// One logical unit of a target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unit {
    pub target: u8,
    pub lun: u16,
}

/// The request for the command block `command` to `unit`. `tag` names it among
/// the commands in flight.
pub fn request(unit: Unit, tag: u64, command: &Command) -> [u8; REQUEST_BYTES] {
    let mut out = [0; REQUEST_BYTES];
    // The one address format of section 5.6.6.1: a 1, the target, and the
    // unit's number in the flat form of SAM-5 section 4.7.
    out[0] = 1;
    out[1] = unit.target;
    out[2..4].copy_from_slice(&(0x4000 | unit.lun & 0x3fff).to_be_bytes());
    out[8..16].copy_from_slice(&tag.to_le_bytes());
    // Simple order, no priority, and no command reference number.
    out[19..19 + command.len].copy_from_slice(&command.block[..command.len]);
    out
}

/// A command block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Command {
    block: [u8; 16],
    len: usize,
}

impl Command {
    fn new(bytes: &[u8]) -> Self {
        let mut block = [0; 16];
        block[..bytes.len()].copy_from_slice(bytes);
        Self { block, len: bytes.len() }
    }

    pub fn test_unit_ready() -> Self {
        Self::new(&[0; 6])
    }

    pub fn inquiry(bytes: u16) -> Self {
        let [high, low] = bytes.to_be_bytes();
        Self::new(&[0x12, 0, 0, high, low, 0])
    }

    /// The units of a target, except the well known ones.
    pub fn report_luns(bytes: u32) -> Self {
        let mut block = [0; 12];
        block[0] = 0xa0;
        block[6..10].copy_from_slice(&bytes.to_be_bytes());
        Self::new(&block)
    }

    pub fn read_capacity_10() -> Self {
        let mut block = [0; 10];
        block[0] = 0x25;
        Self::new(&block)
    }

    pub fn read_capacity_16(bytes: u32) -> Self {
        let mut block = [0; 16];
        block[0] = 0x9e;
        block[1] = 0x10;
        block[10..14].copy_from_slice(&bytes.to_be_bytes());
        Self::new(&block)
    }

    /// The caching page, without block descriptors.
    pub fn mode_sense_caching(bytes: u8) -> Self {
        Self::new(&[0x1a, 0x08, 0x08, 0, bytes, 0])
    }

    pub fn read(block: u64, blocks: u32) -> Self {
        Self::transfer(0x28, 0x88, block, blocks)
    }

    pub fn write(block: u64, blocks: u32) -> Self {
        Self::transfer(0x2a, 0x8a, block, blocks)
    }

    /// Put every completed write on the medium. The answer comes when it is
    /// there: the IMMED bit is clear.
    pub fn synchronize_cache() -> Self {
        let mut block = [0; 10];
        block[0] = 0x35;
        Self::new(&block)
    }

    /// The 10-byte form where the numbers fit it, which every disk has.
    fn transfer(short: u8, long: u8, first: u64, blocks: u32) -> Self {
        match (u32::try_from(first), u16::try_from(blocks)) {
            (Ok(first), Ok(blocks)) => {
                let mut block = [0; 10];
                block[0] = short;
                block[2..6].copy_from_slice(&first.to_be_bytes());
                block[7..9].copy_from_slice(&blocks.to_be_bytes());
                Self::new(&block)
            }
            _ => {
                let mut block = [0; 16];
                block[0] = long;
                block[2..10].copy_from_slice(&first.to_be_bytes());
                block[10..14].copy_from_slice(&blocks.to_be_bytes());
                Self::new(&block)
            }
        }
    }
}

/// What became of a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// It was carried out.
    Good,
    /// It was not, for a reason that has passed: give it again.
    Again,
    /// It was not, and the device needs a moment: give it again after one.
    Later,
    /// There is no such target or unit.
    Absent,
    /// The device does not have the command.
    Unsupported,
    /// It failed.
    Failed(&'static str),
}

/// A verdict, and whether the device reported that writes it had completed,
/// but not yet put on the medium, may be gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Judgment {
    pub verdict: Verdict,
    pub lost: Lost,
}

/// What may be gone of the writes completed before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lost {
    Nothing,
    /// What the write cache held, when the device was reset.
    Cache,
    /// A write that the device reported as completed, and that failed later.
    Write,
}

/// Read an answer. `whole` is for a command that moves an exact number of
/// bytes: one that moved fewer failed, whatever its status says.
pub fn judge(answer: &[u8; ANSWER_BYTES], whole: bool) -> Judgment {
    let residual = u32::from_le_bytes([answer[4], answer[5], answer[6], answer[7]]);
    let plain = |verdict| Judgment { verdict, lost: Lost::Nothing };
    match answer[11] {
        0 => {}
        // The buffers were too small for the command.
        1 => return plain(Verdict::Failed("the SCSI host found the command's buffers too small")),
        2 => return plain(Verdict::Again),
        3 => return plain(Verdict::Absent),
        4 => return Judgment { verdict: Verdict::Again, lost: Lost::Cache },
        5 => return plain(Verdict::Later),
        6 => return plain(Verdict::Again),
        7 => return plain(Verdict::Failed("the SCSI target failed")),
        8 => return plain(Verdict::Failed("the path to the SCSI disk failed")),
        9 => return plain(Verdict::Failed("the SCSI host could not carry out the command")),
        _ => return plain(Verdict::Failed("the SCSI host gave no valid answer")),
    }
    match answer[10] {
        0x00 if whole && residual != 0 => plain(Verdict::Failed("the SCSI disk moved fewer bytes than the command said")),
        0x00 => plain(Verdict::Good),
        0x02 => {
            let written = u32::from_le_bytes([answer[0], answer[1], answer[2], answer[3]]) as usize;
            let judgment = read_sense(&answer[12..12 + written.min(SENSE_BYTES)]);
            match judgment.verdict {
                Verdict::Good if whole && residual != 0 => {
                    plain(Verdict::Failed("the SCSI disk moved fewer bytes than the command said"))
                }
                _ => judgment,
            }
        }
        // BUSY, and TASK SET FULL.
        0x08 | 0x28 => plain(Verdict::Later),
        0x18 => plain(Verdict::Failed("the SCSI disk is reserved for another machine")),
        // TASK ABORTED.
        0x40 => plain(Verdict::Again),
        _ => plain(Verdict::Failed("the SCSI disk answered with a status that is none")),
    }
}

/// Sense data in the fixed form (response codes 70h and 71h) or the descriptor
/// form (72h and 73h) of SPC-4 section 4.5.
fn read_sense(sense: &[u8]) -> Judgment {
    let at = |index: usize| sense.get(index).copied().unwrap_or(0);
    let (deferred, key, code, qualifier) = match at(0) & 0x7f {
        form @ (0x70 | 0x71) => (form == 0x71, at(2) & 0xf, at(12), at(13)),
        form @ (0x72 | 0x73) => (form == 0x73, at(1) & 0xf, at(2), at(3)),
        _ => {
            return Judgment { verdict: Verdict::Failed("the SCSI disk reported an error without a cause"), lost: Lost::Nothing };
        }
    };
    if deferred {
        // An earlier command failed after its answer. This one was not begun.
        return Judgment { verdict: Verdict::Again, lost: Lost::Write };
    }
    let verdict = match (key, code) {
        // NO SENSE, and RECOVERED ERROR: carried out.
        (0x0 | 0x1, _) => Verdict::Good,
        // NOT READY: becoming ready, or an operation in progress.
        (0x2, 0x04) if matches!(qualifier, 0x01 | 0x07 | 0x0a) => Verdict::Later,
        (0x2, _) => Verdict::Failed("the SCSI disk is not ready"),
        (0x3, _) => Verdict::Failed("the medium of the SCSI disk has an error"),
        (0x4, _) => Verdict::Failed("the hardware of the SCSI disk has an error"),
        (0x5, 0x20 | 0x24) => Verdict::Unsupported,
        (0x5, 0x25) => Verdict::Absent,
        (0x5, 0x21) => Verdict::Failed("the SCSI disk has no such block"),
        (0x5, _) => Verdict::Failed("the SCSI disk refused the command"),
        // UNIT ATTENTION: something happened to the disk since the last
        // command, and this one was not begun. Code 29h is a reset.
        (0x6, 0x29) => return Judgment { verdict: Verdict::Again, lost: Lost::Cache },
        (0x6, _) => Verdict::Again,
        (0x7, _) => Verdict::Failed("the SCSI disk is protected from writes"),
        (0xb, _) => Verdict::Again,
        _ => Verdict::Failed("the SCSI disk reported an error"),
    };
    Judgment { verdict, lost: Lost::Nothing }
}

/// Whether INQUIRY data is that of a disk which is there: peripheral qualifier
/// 0 and device type 0.
pub fn is_disk(inquiry: &[u8; 36]) -> bool {
    inquiry[0] == 0
}

/// The vendor and the product of INQUIRY data, as they are to be printed.
pub fn names(inquiry: &[u8; 36]) -> [u8; 24] {
    let mut out = [b' '; 24];
    for (out, &byte) in out.iter_mut().zip(&inquiry[8..32]) {
        if (0x20..0x7f).contains(&byte) {
            *out = byte;
        }
    }
    out
}

/// The units named in REPORT LUNS data: those in the two forms of a number
/// below 16384 (SAM-5 section 4.7).
pub fn reported_luns(data: &[u8]) -> impl Iterator<Item = u16> + '_ {
    let bytes = data.first_chunk::<4>().map_or(0, |length| u32::from_be_bytes(*length) as usize);
    let list = data.get(8..).unwrap_or(&[]);
    list[..list.len().min(bytes)].chunks_exact(8).filter_map(|lun| match lun[0] >> 6 {
        0 if lun[0] == 0 => Some(u16::from(lun[1])),
        1 => Some(u16::from_be_bytes([lun[0], lun[1]]) & 0x3fff),
        _ => None,
    })
}

/// Blocks, and the bytes of one, from READ CAPACITY(10) data. No number of
/// blocks where it does not fit, and READ CAPACITY(16) tells.
pub fn capacity_10(data: &[u8; 8]) -> (Option<u64>, u32) {
    let last = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
    let bytes = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    ((last != u32::MAX).then_some(u64::from(last) + 1), bytes)
}

/// The same from READ CAPACITY(16) data.
pub fn capacity_16(data: &[u8; 32]) -> (Option<u64>, u32) {
    let mut last = [0; 8];
    last.copy_from_slice(&data[..8]);
    let bytes = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
    (u64::from_be_bytes(last).checked_add(1), bytes)
}

/// From MODE SENSE(6) data with the caching page: whether the disk refuses
/// writes, and whether its write cache is on, if the page is there.
pub fn caching(data: &[u8]) -> (bool, Option<bool>) {
    let protected = data.get(2).is_some_and(|byte| byte & 0x80 != 0);
    let page = data.get(3).and_then(|&descriptors| data.get(4 + usize::from(descriptors)..)).unwrap_or(&[]);
    let known = page.first().is_some_and(|code| code & 0x3f == 0x08);
    (protected, page.get(2).filter(|_| known).map(|byte| byte & 0x04 != 0))
}

/// What the driver knows of one disk while it runs.
///
/// A write that the disk completed may still be in its write cache, which a
/// reset empties. The disk then says once, to whichever command comes next,
/// that it was reset. A file system learns it from its next flush, which
/// fails: it asked for those writes to be on the medium, and they may not be.
/// Several file systems can share the disk, on partitions of it, so what is not
/// flushed yet is known for each part of the disk that a holder has (`Writes`).
pub struct Disk {
    unit: Unit,
    /// The write cache is on, or the disk does not say.
    cached: bool,
    /// The bytes of a logical block, which commands count in.
    block_bytes: usize,
    /// Completed writes may be gone since the last flush.
    lost: AtomicBool,
    /// Taken with the queue locked for a command, and alone by a holder that
    /// comes or goes. No other lock is taken under it.
    writes: IrqSpinLock<Writes>,
}

/// A part of a disk, up to the first sector of the next.
#[derive(Clone, Copy)]
struct Part {
    first: u64,
    /// A write to it was completed since the last flush, and one before the
    /// flush that is out.
    unflushed: bool,
    flushing: bool,
    /// The disk's losses when it last lost a write, and whether no holder was
    /// told of that yet.
    lost: u32,
    untold: bool,
    /// The holders whose sectors begin or end where it begins.
    holders: u32,
}

/// The parts that a disk has room for at first: those of eight partitions.
const FIRST_PARTS: usize = 16;

/// The writes that a flush has not put on the medium, by the parts of the disk
/// that its holders have.
struct Writes {
    /// In order, the first one from sector 0 on. They get more room in `hold`
    /// alone, so nothing is allocated with the lock held.
    parts: Vec<Part>,
    /// The writes given to the disk and not returned.
    out: [Option<(u64, u64)>; MAX_CHAINS],
    /// How often completed writes were lost.
    losses: u32,
}

impl Part {
    /// A loss of the disk's write cache takes a write to it.
    fn at_risk(&self) -> bool {
        self.unflushed || self.flushing
    }
}

impl Writes {
    fn new() -> Option<Self> {
        let mut parts = Vec::new();
        parts.try_reserve_exact(FIRST_PARTS).ok()?;
        parts.push(Part { first: 0, unflushed: false, flushing: false, lost: 0, untold: false, holders: 0 });
        Some(Self { parts, out: [None; MAX_CHAINS], losses: 0 })
    }

    /// The part that has `sector`.
    fn at(&self, sector: u64) -> usize {
        self.parts.partition_point(|part| part.first <= sector) - 1
    }

    /// Let a part begin at `sector`, for one more holder. Both halves of the one
    /// that is cut there may have what it had. Without room, the part stays
    /// whole, and its holders can hear of each other's losses.
    fn cut(&mut self, sector: u64) {
        let mut at = self.at(sector);
        let part = self.parts[at];
        if part.first != sector {
            if self.parts.len() == self.parts.capacity() {
                return;
            }
            at += 1;
            self.parts.insert(at, Part { first: sector, holders: 0, ..part });
        }
        self.parts[at].holders += 1;
    }

    /// Join the parts that are apart for no holder now. Each holder has both of
    /// two such parts or none, so the later loss stands for both. Those of which
    /// one alone has a write to lose, or a loss to tell, stay apart until a flush
    /// or the next holder, who may have only the other.
    fn join(&mut self) {
        self.parts.dedup_by(|part, before| {
            let same = part.holders == 0
                && (part.unflushed, part.flushing, part.untold) == (before.unflushed, before.flushing, before.untold);
            if same {
                before.lost = before.lost.max(part.lost);
            }
            same
        });
    }

    /// Run `each` for the parts that have some of `sectors`.
    fn within(&mut self, sectors: &Range<u64>, each: impl FnMut(&mut Part)) {
        let first = self.at(sectors.start);
        self.parts[first..].iter_mut().take_while(|part| part.first < sectors.end).for_each(each);
    }

    /// The writes that are not flushed are lost. The ones that are out may have
    /// been completed before the reset, with their answers not read yet.
    /// `certain` says that one was lost, so if none is known, it can be anywhere.
    /// Returns whether there was a loss.
    fn lose(&mut self, certain: bool) -> bool {
        let out = self.out;
        for write in out.into_iter().flatten() {
            self.within(&(write.0..write.1), |part| part.unflushed = true);
        }
        let parts = &mut self.parts;
        let all = !parts.iter().any(Part::at_risk);
        if all && !certain {
            return false;
        }
        self.losses += 1;
        for part in parts.iter_mut().filter(|part| all || part.at_risk()) {
            part.lost = self.losses;
            part.untold = true;
        }
        true
    }
}

impl Disk {
    /// None without the memory for it.
    pub fn new(unit: Unit, cached: bool, block_bytes: usize) -> Option<Self> {
        let writes = IrqSpinLock::new(Writes::new()?);
        Some(Self { unit, cached, block_bytes, lost: AtomicBool::new(false), writes })
    }

    /// The losses that a new holder of `sectors` begins with. One that nobody
    /// was told of is not among them: the writes may be of a holder that is
    /// gone. These sectors are a part of the disk until `release`. This can
    /// allocate, so not with the queue locked.
    pub fn hold(&self, sectors: Range<u64>) -> u32 {
        // Declared first, so what it holds in the end is freed without the lock.
        let mut room: Vec<Part> = Vec::new();
        let mut writes = self.writes.lock();
        writes.join();
        while writes.parts.capacity() - writes.parts.len() < 2 {
            let parts = writes.parts.capacity() * 2;
            drop(writes);
            let reserved = room.try_reserve_exact(parts).is_ok();
            writes = self.writes.lock();
            if !reserved {
                break;
            }
            // Another holder can have made more room in between.
            if room.capacity() > writes.parts.capacity() {
                room.append(&mut writes.parts);
                core::mem::swap(&mut room, &mut writes.parts);
            }
        }
        writes.cut(sectors.start);
        writes.cut(sectors.end);
        let mut known = writes.losses;
        writes.within(&sectors, |part| {
            if part.untold {
                known = known.min(part.lost - 1);
            }
        });
        known
    }

    /// A holder of `sectors` is gone. This frees no memory: a descriptor may
    /// close with other locks held.
    pub fn release(&self, sectors: Range<u64>) {
        let mut writes = self.writes.lock();
        for sector in [sectors.start, sectors.end] {
            let at = writes.at(sector);
            let part = &mut writes.parts[at];
            if part.first == sector {
                part.holders = part.holders.saturating_sub(1);
            }
        }
    }

    /// Whether completed writes to `sectors` may be gone since the losses were
    /// `known`. With the queue locked, as the two below.
    pub fn lost_since(&self, known: u32, sectors: Range<u64>) -> bool {
        let mut lost = false;
        self.writes.lock().within(&sectors, |part| {
            if part.lost > known {
                part.untold = false;
                lost = true;
            }
        });
        lost
    }

    #[cfg(test)]
    #[allow(dead_code)] // The driver's own host test does not ask.
    pub fn parts(&self) -> usize {
        self.writes.lock().parts.len()
    }

    /// Whether a loss has come since the last flush.
    pub fn lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }

    /// The same, and the flush has ended.
    pub fn take_lost(&self) -> bool {
        self.lost.swap(false, Ordering::AcqRel)
    }

    /// The request for `kind` (a `request_type`) of `bytes` bytes at `sector`.
    pub fn request(&self, tag: u32, kind: u32, sector: u64, bytes: usize) -> [u8; REQUEST_BYTES] {
        let block = sector / (self.block_bytes / SECTOR_BYTES) as u64;
        let blocks = (bytes / self.block_bytes) as u32;
        let command = match kind {
            request_type::IN => Command::read(block, blocks),
            request_type::OUT => Command::write(block, blocks),
            _ => Command::synchronize_cache(),
        };
        request(self.unit, u64::from(tag), &command)
    }

    /// A command of `kind` for `bytes` bytes at `sector` is on its way.
    pub fn given(&self, kind: u32, sector: u64, bytes: usize) {
        if kind == request_type::OUT {
            let mut writes = self.writes.lock();
            if let Some(free) = writes.out.iter_mut().find(|write| write.is_none()) {
                *free = Some((sector, sector + (bytes / SECTOR_BYTES) as u64));
            }
        } else if kind == request_type::FLUSH {
            // The writes that end from here on are for the next flush.
            for part in &mut self.writes.lock().parts {
                part.flushing |= core::mem::take(&mut part.unflushed);
            }
        }
    }

    /// Read the answer to the command that `given` was told of.
    pub fn settle(&self, kind: u32, sector: u64, bytes: usize, answer: &[u8; ANSWER_BYTES]) -> Verdict {
        let Judgment { verdict, lost } = judge(answer, kind != request_type::FLUSH);
        let written = (sector, sector + (bytes / SECTOR_BYTES) as u64);
        let mut writes = self.writes.lock();
        if kind == request_type::OUT {
            if let Some(write) = writes.out.iter_mut().find(|write| **write == Some(written)) {
                *write = None;
            }
        }
        let gone = match lost {
            Lost::Write => writes.lose(true),
            Lost::Cache if self.cached => writes.lose(false),
            // After a flush that failed, the disk may drop what it could not
            // write, and carry out the next one.
            _ if kind == request_type::FLUSH && matches!(verdict, Verdict::Failed(_)) => writes.lose(false),
            _ => false,
        };
        if gone {
            self.lost.store(true, Ordering::Release);
        }
        if kind == request_type::FLUSH {
            for part in &mut writes.parts {
                let flushing = core::mem::take(&mut part.flushing);
                part.unflushed |= flushing && verdict != Verdict::Good;
            }
        } else if kind == request_type::OUT && verdict == Verdict::Good {
            writes.within(&(written.0..written.1), |part| part.unflushed = true);
        }
        verdict
    }
}
