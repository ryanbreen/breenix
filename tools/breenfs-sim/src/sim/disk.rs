//! A virtio-blk disk with WRITE and FLUSH only (VirtIO 1.2, 5.2; no FUA) and
//! a volatile write cache, held sparsely in memory.
//!
//! Each block-layer call goes to the engine's device model, which advances
//! the caller's virtual clock and records the request. With crash tracking
//! on, the disk keeps the image as of tracking's start and each write since,
//! with the position of each completed flush, so `crash` can build the image
//! a power loss at any point leaves: everything before the last completed
//! flush, plus any subset of the later writes, each possibly torn at a
//! 512-byte sector boundary.
use super::{costs, engine};
use crate::block::{BlockDevice, BlockError};
use std::collections::HashMap;
use std::sync::Mutex;

pub const SECTOR: usize = 512;
const CHUNK: usize = 64 << 10;

/// Whether started writes stay in flight (the default, as the ARM64 MMIO
/// driver keeps them, DEV-312(3)); `BREENFS_SIM_ASYNC_WRITES=0` writes each
/// one synchronously, as the driver did before, for an A/B in one tree.
fn async_writes() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("BREENFS_SIM_ASYNC_WRITES").is_none_or(|value| value != "0"))
}

#[derive(Clone)]
pub struct Write {
    pub sector: u64,
    pub data: Vec<u8>,
}

#[derive(Clone, Default)]
pub struct Track {
    sectors: u64,
    base: HashMap<u64, Box<[u8]>>,
    pub writes: Vec<Write>,
    /// For each completed flush, the number of writes before it.
    pub flushes: Vec<usize>,
}

struct Inner {
    chunks: HashMap<u64, Box<[u8]>>,
    track: Option<Track>,
    /// Writes touching these sectors fail with an I/O error (a fault site).
    fail: Option<std::ops::Range<u64>>,
}

pub struct SimDisk {
    sectors: u64,
    inner: Mutex<Inner>,
}

impl SimDisk {
    pub fn new(bytes: u64) -> Self {
        Self {
            sectors: bytes / SECTOR as u64,
            inner: Mutex::new(Inner { chunks: HashMap::new(), track: None, fail: None }),
        }
    }

    /// A disk holding `image` (a whole-disk image).
    pub fn from_bytes(image: &[u8]) -> Self {
        let disk = Self::new(image.len() as u64);
        disk.load(0, image);
        disk
    }

    /// Load a sparse raw image file: only its allocated extents are read.
    pub fn from_sparse_file(path: &std::path::Path) -> std::io::Result<Self> {
        use std::os::unix::fs::FileExt;
        use std::os::unix::io::AsRawFd;
        let file = std::fs::File::open(path)?;
        let len = file.metadata()?.len();
        let disk = Self::new(len);
        let fd = file.as_raw_fd();
        let mut at: i64 = 0;
        let mut buffer = vec![0u8; 8 << 20];
        while (at as u64) < len {
            // SAFETY: lseek on a file descriptor this function owns.
            let data = unsafe { libc::lseek(fd, at, libc::SEEK_DATA) };
            if data < 0 {
                break;
            }
            // SAFETY: as above.
            let hole = unsafe { libc::lseek(fd, data, libc::SEEK_HOLE) };
            let end = if hole < 0 { len as i64 } else { hole };
            let mut offset = data as u64;
            while offset < end as u64 {
                let want = ((end as u64 - offset) as usize).min(buffer.len());
                file.read_exact_at(&mut buffer[..want], offset)?;
                disk.load(offset, &buffer[..want]);
                offset += want as u64;
            }
            at = end;
        }
        Ok(disk)
    }

    /// An independent disk holding this disk's current contents.
    pub fn fork(&self) -> Self {
        let inner = self.inner.lock().unwrap();
        Self {
            sectors: self.sectors,
            inner: Mutex::new(Inner { chunks: inner.chunks.clone(), track: None, fail: None }),
        }
    }

    fn load(&self, offset: u64, bytes: &[u8]) {
        let mut inner = self.inner.lock().unwrap();
        Self::put(&mut inner.chunks, offset, bytes, true);
    }

    fn put(chunks: &mut HashMap<u64, Box<[u8]>>, offset: u64, bytes: &[u8], skip_zero: bool) {
        let mut done = 0;
        while done < bytes.len() {
            let at = offset + done as u64;
            let index = at / CHUNK as u64;
            let within = (at % CHUNK as u64) as usize;
            let n = (CHUNK - within).min(bytes.len() - done);
            let piece = &bytes[done..done + n];
            if skip_zero && !chunks.contains_key(&index) && piece.iter().all(|&b| b == 0) {
                done += n;
                continue;
            }
            let chunk = chunks.entry(index).or_insert_with(|| vec![0u8; CHUNK].into_boxed_slice());
            chunk[within..within + n].copy_from_slice(piece);
            done += n;
        }
    }

    fn get(chunks: &HashMap<u64, Box<[u8]>>, offset: u64, out: &mut [u8]) {
        let mut done = 0;
        while done < out.len() {
            let at = offset + done as u64;
            let index = at / CHUNK as u64;
            let within = (at % CHUNK as u64) as usize;
            let n = (CHUNK - within).min(out.len() - done);
            match chunks.get(&index) {
                Some(chunk) => out[done..done + n].copy_from_slice(&chunk[within..within + n]),
                None => out[done..done + n].fill(0),
            }
            done += n;
        }
    }

    pub fn bytes(&self) -> u64 {
        self.sectors * SECTOR as u64
    }

    /// Write the image to `path` as a sparse file: only chunks ever written.
    pub fn write_sparse(&self, path: &std::path::Path) -> std::io::Result<()> {
        use std::os::unix::fs::FileExt;
        let file = std::fs::File::create(path)?;
        file.set_len(self.bytes())?;
        let inner = self.inner.lock().unwrap();
        for (index, chunk) in &inner.chunks {
            file.write_all_at(chunk, index * CHUNK as u64)?;
        }
        Ok(())
    }

    /// Start recording writes and flushes from the current image.
    pub fn track(&self) {
        let mut inner = self.inner.lock().unwrap();
        let base = inner.chunks.clone();
        inner.track = Some(Track { sectors: self.sectors, base, ..Default::default() });
    }

    pub fn take_track(&self) -> Option<Track> {
        self.inner.lock().unwrap().track.take()
    }

    /// Fail each later write that touches `sectors`; an empty argument ends the fault.
    pub fn fail_writes(&self, sectors: Option<std::ops::Range<u64>>) {
        self.inner.lock().unwrap().fail = sectors;
    }

    /// Writes and completed flushes recorded so far.
    pub fn position(&self) -> (usize, usize) {
        let inner = self.inner.lock().unwrap();
        inner.track.as_ref().map_or((0, 0), |track| (track.writes.len(), track.flushes.len()))
    }

    fn write_at(&self, sector: u64, bytes: &[u8]) -> Result<(), BlockError> {
        if sector + (bytes.len() / SECTOR) as u64 > self.sectors || bytes.len() % SECTOR != 0 {
            return Err(BlockError::OutOfBounds);
        }
        let end = sector + (bytes.len() / SECTOR) as u64;
        if self.inner.lock().unwrap().fail.as_ref().is_some_and(|fail| sector < fail.end && fail.start < end) {
            return Err(BlockError::IoError);
        }
        // A call larger than the window is timed as calls of one window
        // each, as the driver's transfer keeps at most a window in flight.
        let calls: Vec<_> = bytes
            .chunks(costs::WINDOW_BYTES)
            .enumerate()
            .map(|(index, piece)| {
                let at = sector * SECTOR as u64 + (index * costs::WINDOW_BYTES) as u64;
                (engine::Kind::Write, at, piece.len() as u64)
            })
            .collect();
        engine::device_calls(&calls, || {
            let mut inner = self.inner.lock().unwrap();
            Self::put(&mut inner.chunks, sector * SECTOR as u64, bytes, false);
            if let Some(track) = inner.track.as_mut() {
                track.writes.push(Write { sector, data: bytes.to_vec() });
            }
        });
        Ok(())
    }

    /// A write the caller does not wait for (DEV-312(3)): the image and the
    /// crash track take its bytes at submission, as the driver copies them
    /// then; whether it reached the media before a crash is the track's
    /// choice, as for any write after the last completed flush. The ticket
    /// carries the completion time.
    fn start_at(&self, sector: u64, bytes: &[u8]) -> Result<crate::block::WriteTicket, BlockError> {
        if sector + (bytes.len() / SECTOR) as u64 > self.sectors || bytes.len() % SECTOR != 0 {
            return Err(BlockError::OutOfBounds);
        }
        let end = sector + (bytes.len() / SECTOR) as u64;
        if self.inner.lock().unwrap().fail.as_ref().is_some_and(|fail| sector < fail.end && fail.start < end) {
            return Err(BlockError::IoError);
        }
        let done = engine::device_start(sector * SECTOR as u64, bytes.len() as u64, || {
            let mut inner = self.inner.lock().unwrap();
            Self::put(&mut inner.chunks, sector * SECTOR as u64, bytes, false);
            if let Some(track) = inner.track.as_mut() {
                track.writes.push(Write { sector, data: bytes.to_vec() });
            }
        });
        Ok(crate::block::WriteTicket { slot: 0, token: done, record: 0, bytes: bytes.len() })
    }

    fn read_at(&self, sector: u64, out: &mut [u8]) -> Result<(), BlockError> {
        if sector + (out.len() / SECTOR) as u64 > self.sectors || out.len() % SECTOR != 0 {
            return Err(BlockError::OutOfBounds);
        }
        let call = [(engine::Kind::Read, sector * SECTOR as u64, out.len() as u64)];
        engine::device_calls(&call, || {
            let inner = self.inner.lock().unwrap();
            Self::get(&inner.chunks, sector * SECTOR as u64, out);
        });
        Ok(())
    }
}

impl BlockDevice for SimDisk {
    fn block_size(&self) -> usize {
        SECTOR
    }
    fn num_blocks(&self) -> u64 {
        self.sectors
    }
    fn max_single_write_bytes(&self) -> usize {
        costs::CHAIN_BYTES
    }
    fn max_write_window_bytes(&self) -> usize {
        costs::WINDOW_BYTES
    }
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        self.read_at(block, &mut bytes[..SECTOR])
    }
    fn read_blocks(&self, first: u64, count: usize, bytes: &mut [u8]) -> Result<(), BlockError> {
        self.read_at(first, &mut bytes[..count * SECTOR])
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        self.write_at(block, &bytes[..SECTOR])
    }
    fn write_blocks(&self, first: u64, count: usize, bytes: &[u8]) -> Result<(), BlockError> {
        self.write_at(first, &bytes[..count * SECTOR])
    }
    fn start_write(&self, first: u64, bytes: &[u8]) -> Result<Option<crate::block::WriteTicket>, BlockError> {
        if !async_writes() {
            return self.write_at(first, bytes).map(|()| None);
        }
        self.start_at(first, bytes).map(Some)
    }
    fn finish_write(&self, ticket: crate::block::WriteTicket) -> Result<(), BlockError> {
        engine::device_await(ticket.token);
        Ok(())
    }
    fn max_started_write_bytes(&self) -> usize {
        if async_writes() { costs::CHAIN_BYTES } else { 0 }
    }
    fn flush(&self) -> Result<(), BlockError> {
        engine::device_calls(&[(engine::Kind::Flush, 0, 0)], || {
            let mut inner = self.inner.lock().unwrap();
            if let Some(track) = inner.track.as_mut() {
                let n = track.writes.len();
                track.flushes.push(n);
            }
        });
        Ok(())
    }
}

impl Track {
    /// The image a crash leaves with the first `durable` writes persisted
    /// and, of the writes after them, those `keep` selects, each cut to the
    /// sectors its mask keeps (a torn write).
    pub fn disk(&self, durable: usize, keep: &[(usize, Option<Vec<bool>>)]) -> SimDisk {
        let mut chunks = self.base.clone();
        let mut apply = |write: &Write, sectors: Option<&Vec<bool>>| {
            for (index, sector) in write.data.chunks(SECTOR).enumerate() {
                if sectors.is_some_and(|mask| !mask[index]) {
                    continue;
                }
                let at = (write.sector + index as u64) * SECTOR as u64;
                SimDisk::put(&mut chunks, at, sector, false);
            }
        };
        for write in &self.writes[..durable] {
            apply(write, None);
        }
        for (index, mask) in keep {
            apply(&self.writes[*index], mask.as_ref());
        }
        SimDisk {
            sectors: self.sectors,
            inner: Mutex::new(Inner { chunks, track: None, fail: None }),
        }
    }
}
