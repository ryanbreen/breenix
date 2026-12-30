//! Power cuts while many writers write their files again in place and make new
//! ones, before, during, and after a commit. The writers take turns from one
//! thread, so that every run builds the same images; inside the commit they
//! run while its generation is frozen and its data is on the way to the disk.
//!
//! Each page holds one stamp (file, page, version) over and over. In a
//! recovered image each page must hold one whole version: none older than the
//! last one its file's finished fsync covered, and none that was not written
//! before the cut.
use super::super::engine;
use super::super::image;
use super::{mount_disk, split, subsets, walk, Checker, Fs, SimDisk, VOLUME};
use crate::breenfs::format::BLOCK_SIZE;
use crate::breenfs::preempt::context::{self, Event};
use crate::breenfs::vfs::measurement;
use crate::fs::attrs::InodeAttrs;
use crate::fs::errno::Errno;
use crate::fs::vfs::{FileSystem, NodeKind, WriteAt, WriteReq};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

const WRITERS: usize = 6;
const PAGES: usize = 24;
const EVERY_SUBSET: usize = 5;

/// (writes, flushes) the disk had taken.
type Position = (usize, usize);

/// What one page was given, in order: when each version's write began, and the
/// positions at which an fsync that covered a version had finished.
#[derive(Default)]
struct Page {
    began: Vec<Position>,
    synced: Vec<(Position, u64)>,
}

/// The pages of every file by path. Version 0 is "never written": 0x00.
type Log = BTreeMap<String, Vec<Page>>;

fn stamp(path: &str, page: usize, version: u64) -> [u8; 8] {
    let name = path.bytes().fold(7u64, |hash, byte| hash.wrapping_mul(31).wrapping_add(byte.into())) & 0xffff;
    (version << 32 | name << 12 | page as u64).to_le_bytes()
}

struct Writers<'a> {
    fs: &'a Fs,
    disk: &'a SimDisk,
    log: &'a mut Log,
}

impl Writers<'_> {
    fn create(&mut self, path: &str) -> Result<(), Errno> {
        let (dir, name) = split(self.fs, path)?;
        self.fs.create_open(dir, name, NodeKind::Regular, &|_| Ok(InodeAttrs::new(0o644, 0, 0)), &mut |_| Ok(()))?;
        self.log.insert(path.into(), Vec::new());
        Ok(())
    }

    fn write(&mut self, path: &str, page: usize) -> Result<(), Errno> {
        let pages = self.log.get_mut(path).ok_or(Errno(2))?;
        while pages.len() <= page {
            pages.push(Page::default());
        }
        pages[page].began.push(self.disk.position());
        let data = stamp(path, page, pages[page].began.len() as u64).repeat(BLOCK_SIZE / 8);
        let node = self.fs.open(walk(self.fs, path)?)?;
        let req = WriteReq { at: WriteAt::Offset((page * BLOCK_SIZE) as u64), limit: u64::MAX, clear_setid: false };
        let written = self.fs.write(&node, req, &data).map_err(|error| error.errno())?;
        if written.bytes == data.len() { Ok(()) } else { Err(Errno(super::ENOSPC)) }
    }

    fn fsync(&mut self, path: &str) -> Result<(), Errno> {
        let node = self.fs.open(walk(self.fs, path)?)?;
        self.fs.fsync(&node, false)?;
        let done = self.disk.position();
        for page in self.log.get_mut(path).ok_or(Errno(2))? {
            page.synced.push((done, page.began.len() as u64));
        }
        Ok(())
    }

    /// Each writer in turn writes some of its pages again, in place, and makes
    /// one small file; every other one waits for the disk.
    fn round(&mut self, round: usize) -> Result<(), Errno> {
        for step in 0..4 {
            for writer in 0..WRITERS {
                self.write(&format!("w{writer}"), (round * 11 + step * 7 + writer) % PAGES)?;
            }
        }
        for writer in 0..WRITERS {
            let small = format!("w{writer}-{round}");
            self.create(&small)?;
            self.write(&small, 0)?;
            if (writer + round) % 2 == 0 {
                self.fsync(&format!("w{writer}"))?;
                self.fsync(&small)?;
            }
        }
        Ok(())
    }
}

fn errno(what: &str, e: Errno) -> String {
    format!("{what}: errno {}", e.0)
}

fn check(disk: SimDisk, log: &Log, durable: usize, boundary: usize) -> Result<(), String> {
    let fs = mount_disk(Arc::new(disk)).map_err(|e| errno("recovery mount", e))?;
    for (path, pages) in log {
        let covered = |page: &Page| page.synced.iter().filter(|(at, _)| at.1 <= boundary && at.0 <= durable).map(|s| s.1).max();
        let node = match walk(fs.as_ref(), path) {
            Ok(ino) => fs.open(ino).map_err(|e| errno("recovered read", e))?,
            Err(_) if pages.iter().all(|page| covered(page).is_none()) => continue,
            Err(e) => return Err(errno("recovered read of a file that fsync confirmed", e)),
        };
        for (index, page) in pages.iter().enumerate() {
            let mut bytes = vec![0u8; BLOCK_SIZE];
            fs.read(&node, (index * BLOCK_SIZE) as u64, &mut bytes).map_err(|e| errno("recovered read", e))?;
            let from = covered(page).unwrap_or(0);
            let to = page.began.iter().filter(|at| at.1 <= boundary).count() as u64;
            let whole = |version: u64| {
                let want = if version == 0 { [0; 8] } else { stamp(path, index, version) };
                bytes.chunks_exact(8).all(|chunk| chunk == want)
            };
            if !(from..=to).any(whole) {
                let found = u64::from_le_bytes(bytes[..8].try_into().unwrap()) >> 32;
                return Err(format!("page {index} of {path} is not allowed: found version {found}, allowed {from}..={to} whole"));
            }
        }
    }
    let mut later = Log::new();
    let nowhere = SimDisk::from_bytes(&[]);
    let mut post = Writers { fs: &fs, disk: &nowhere, log: &mut later };
    post.create("post").and_then(|()| post.write("post", 0)).and_then(|()| post.fsync("post")).map_err(|e| errno("post-recovery", e))
}

/// The images built, and the failures among them. `selftest`: the disk loses
/// its last completed flush, which must be reported as lost fsyncs.
pub fn cuts(checker: &mut Checker, selftest: bool) -> Result<(usize, Vec<String>), String> {
    let disk = Arc::new(SimDisk::from_bytes(&image::mkfs(VOLUME)?));
    let fs = mount_disk(disk.clone()).map_err(|e| errno("mount", e))?;
    let log = Arc::new(Mutex::new(Log::new()));
    {
        let mut log = log.lock().unwrap();
        let mut writers = Writers { fs: &fs, disk: &disk, log: &mut log };
        for writer in 0..WRITERS {
            let path = format!("w{writer}");
            writers.create(&path).map_err(|e| errno("setup", e))?;
            for page in 0..PAGES {
                writers.write(&path, page).map_err(|e| errno("setup", e))?;
            }
        }
    }
    // Each commit opens the next generation at its own time: the three times rise.
    measurement::service_at(&fs, u64::MAX / 8).map_err(|e| errno("setup commit", e))?;
    // The first versions are on the disk: that is what an fsync would say.
    for page in log.lock().unwrap().values_mut().flatten() {
        page.began[0] = (0, 0);
        page.synced.push(((0, 0), 1));
    }
    disk.track();
    let round = |fs: &Arc<Fs>, disk: &SimDisk, log: &Mutex<Log>, round: usize| {
        let mut log = log.lock().unwrap();
        Writers { fs, disk, log: &mut log }.round(round).map_err(|e| errno("a round of the writers", e))
    };
    round(&fs, &disk, &log, 0)?;
    let (send, receive) = std::sync::mpsc::channel();
    let mut sender = Some(send);
    let (inner_fs, inner_disk, inner_log) = (fs.clone(), disk.clone(), log.clone());
    context::observer(Some(Box::new(move |event| {
        if !matches!(event, Event::Phase { op: "commit", phase: "drain-dirty", begin: true }) {
            return;
        }
        let Some(sender) = sender.take() else { return };
        // Another thread, so that the writers do not run as the publisher.
        let result = std::thread::scope(|scope| scope.spawn(|| round(&inner_fs, &inner_disk, &inner_log, 1)).join())
            .unwrap_or_else(|_| Err("the writers panicked".into()));
        let _ = sender.send(result);
    })));
    let installed = measurement::service_at(&fs, u64::MAX / 4);
    engine::install_thread();
    installed.map_err(|e| errno("commit", e))?;
    receive.try_recv().map_err(|_| "the commit did not freeze a generation")??;
    round(&fs, &disk, &log, 2)?;
    measurement::service_at(&fs, u64::MAX / 2).map_err(|e| errno("last commit", e))?;
    let track = disk.take_track().ok_or("missing write track")?;
    let log = log.lock().unwrap();
    let (mut images, mut failures) = (0, Vec::new());
    for boundary in 0..=track.flushes.len() {
        let ends = |at: usize| if at == 0 { 0 } else { track.flushes[at - 1] };
        let (durable, tail) = (ends(boundary), track.flushes.get(boundary).copied().unwrap_or(track.writes.len()));
        let (from, to) = if selftest && boundary > 0 { (ends(boundary - 1), ends(boundary - 1)) } else { (durable, tail) };
        for (label, keep) in subsets(from..to, &track, EVERY_SUBSET, boundary as u64 + 1) {
            let case = format!("many writers, flush{boundary} {label}");
            let cut = track.disk(from, &keep);
            checker.submit(case.clone(), &cut);
            images += 1;
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check(cut, &log, durable, boundary)));
            if let Err(error) = outcome.unwrap_or_else(|_| Err("panicked".into())) {
                failures.push(format!("{case}: {error}"));
            }
        }
    }
    Ok((images, failures))
}
