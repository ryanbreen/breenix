//! Swap and out-of-memory cases for the users suite (kernel wave 2, K41;
//! docs/devices/swap.md).
//!
//! Sources: swapon(2), madvise(2), mlock(2), mprotect(2), proc_swaps(5), proc_meminfo(5),
//! proc_vmstat(5), proc_pid_oom_score(5), syslog(2), and sysinfo(2). The
//! `SWAP_FLAG_*` values are interface facts from the published ABI header
//! sys/swap.h; the call numbers are the rust-lang libc crate's.
//!
//! Each area is a loop device on a file the case made, so no disk of the
//! machine is touched. An area is turned off when its case ends, passing or
//! failing. One the runner kills leaves its area on: a device that is swap has a
//! user, so it does not detach by itself.
use super::suite_loop_needs::{
    make_volume, node, request, text, write_at, Info, Loop, LOOP_CLR_FD, LOOP_SET_FD, LOOP_SET_STATUS64, NOTHING,
};
use super::suite_mount::{mount, umount, Mounted};
use super::{
    as_user, chmod, cpath, ok, read_all, refused, sc, status_text, try_open, wait, want, Checked, Dir, A, EPERM, O_WRONLY,
    PROT_READ, PROT_WRITE, SIGKILL,
};
use breenix_suite::suite::{case_ms_left, CaseResult};
use libbreenix::io;
use libbreenix::process::{self, ForkResult};
use libbreenix::syscall::nr::{MADVISE, MMAP, MREMAP, MUNMAP, PRLIMIT64, SWAPOFF, SWAPON, SYSLOG};
use std::cell::Cell;
use std::fs::{File, OpenOptions};
use std::io::{self as std_io, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

const ENOENT: i64 = 2;
const ENOMEM: i64 = 12;
const EACCES: i64 = 13;
const EBUSY: i64 = 16;
const EINVAL: i64 = 22;
const EROFS: i64 = 30;

#[cfg(target_arch = "x86_64")]
const SYSINFO: u64 = 99;
#[cfg(target_arch = "x86_64")]
const MLOCK: u64 = 149;
#[cfg(target_arch = "x86_64")]
const MPROTECT: u64 = 10;
#[cfg(target_arch = "aarch64")]
const SYSINFO: u64 = 179;
#[cfg(target_arch = "aarch64")]
const MLOCK: u64 = 228;
#[cfg(target_arch = "aarch64")]
const MPROTECT: u64 = 226;

const SWAP_FLAG_PREFER: u64 = 0x8000;
/// SWAP_FLAG_DISCARD, and with it one of its two policies.
const DISCARD: u64 = 0x1_0000;
const DISCARD_ONCE: u64 = 0x2_0000;
const DISCARD_PAGES: u64 = 0x4_0000;
const MAP_SHARED: u64 = 1;
const MAP_PRIVATE: u64 = 2;
const MAP_FIXED: u64 = 0x10;
const MAP_ANONYMOUS: u64 = 0x20;
const MADV_DONTNEED: u64 = 4;
const MADV_PAGEOUT: u64 = 21;

const PAGE: usize = 4096;
const WORDS: usize = PAGE / 8;

fn swapon(path: &str, flags: u64) -> i64 {
    sc(SWAPON, &[cpath(path).as_ptr() as u64, flags])
}

fn swapoff(path: &str) -> i64 {
    sc(SWAPOFF, &[cpath(path).as_ptr() as u64])
}

/// The page mkswap(8) writes for an area whose last page is `last`: 1024 bytes
/// for a boot loader, then the version, the last page, and the count of bad
/// pages; and the signature at the page's end.
fn header(last: u32) -> Vec<u8> {
    let mut page = vec![0; PAGE];
    for (index, word) in [1, last, 0].into_iter().enumerate() {
        page[1024 + 4 * index..][..4].copy_from_slice(&u32::to_le_bytes(word));
    }
    page[PAGE - 10..].copy_from_slice(b"SWAPSPACE2");
    page
}

/// A loop device on a file with a swap header.
struct Area {
    on: Cell<bool>,
    device: Loop,
    file: String,
    dir: Dir,
}

impl Area {
    /// `pages` pages, the header's included. The file is sparse, so it takes
    /// only the space of the pages that are written to it.
    fn new(name: &str, pages: u32) -> Result<Self, String> {
        let dir = Dir::at(&format!("/home/users-{}-{name}", super::pid()), 0o755, 0, 0)?;
        let file = dir.path("area");
        // Other processes' pages go here too, so the file is root's alone.
        let create = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&file);
        let mut data = text("create the area", create)?;
        text("size the area", data.set_len(u64::from(pages) * PAGE as u64))?;
        write_at(&mut data, 0, &header(pages - 1))?;
        drop(data);
        let device = Loop::new()?;
        device.attach(&file)?;
        Ok(Self { on: Cell::new(false), device, file, dir })
    }

    fn node(&self) -> String {
        node(self.device.number)
    }

    fn turn_on(&self, flags: u64) -> Checked {
        ok("swapon", swapon(&self.node(), flags))?;
        self.on.set(true);
        Ok(())
    }

    fn turn_off(&self) -> Checked {
        ok("swapoff", swapoff(&self.node()))?;
        self.on.set(false);
        want(self.listed()?.is_none(), "/proc/swaps lists an area that is off")
    }

    /// The type, size, use, and priority /proc/swaps gives, the sizes in KiB.
    fn listed(&self) -> Result<Option<(String, u64, u64, i64)>, String> {
        let table = text("read /proc/swaps", std::fs::read_to_string("/proc/swaps"))?;
        let mut lines = table.lines();
        let heading: Vec<&str> = lines.next().unwrap_or("").split_whitespace().collect();
        want(heading == ["Filename", "Type", "Size", "Used", "Priority"], format!("the heading is {heading:?}"))?;
        let name = self.node();
        let Some(line) = lines.find(|line| line.split_whitespace().next() == Some(name.as_str())) else {
            return Ok(None);
        };
        let bad = || format!("/proc/swaps has the line {line:?}");
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [_, kind, size, used, priority] = fields[..] else { return Err(bad()) };
        let number = |field: &str| field.parse::<i64>().map_err(|_| bad());
        Ok(Some((kind.to_string(), number(size)? as u64, number(used)? as u64, number(priority)?)))
    }

    /// The pages of the area that are in use.
    fn used(&self) -> Result<usize, String> {
        let (_, _, used, _) = self.listed()?.ok_or("/proc/swaps does not list the area")?;
        Ok(used as usize * 1024 / PAGE)
    }

    fn want_used(&self, pages: usize, when: &str) -> Checked {
        let used = self.used()?;
        want(used == pages, format!("{when}, {used} pages of the area are in use, not {pages}"))
    }
}

impl Drop for Area {
    fn drop(&mut self) {
        if self.on.get() {
            swapoff(&self.node());
        }
    }
}

/// The number after `name` in a /proc file of names and values.
fn figure(file: &str, name: &str) -> Result<u64, String> {
    let table = text(file, std::fs::read_to_string(file))?;
    table
        .lines()
        .filter_map(|line| line.split_once(|c: char| c == ':' || c == ' '))
        .find(|(key, _)| *key == name)
        .and_then(|(_, value)| value.split_whitespace().next()?.parse().ok())
        .ok_or_else(|| format!("{file} has no {name}"))
}

/// The pages of the calling process that are in swap.
fn swapped() -> Result<usize, String> {
    Ok(figure("/proc/self/status", "VmSwap")? as usize * 1024 / PAGE)
}

fn map(bytes: usize, sharing: u64) -> Result<u64, String> {
    let at = sc(MMAP, &[0, bytes as u64, PROT_READ | PROT_WRITE, sharing | MAP_ANONYMOUS, u64::MAX, 0]);
    ok("mmap", at).map(|at| at as u64)
}

/// Private pages of the case's own. Each word depends on a seed and its place,
/// so a page that is stale, empty, or another page's is seen.
struct Pages {
    at: u64,
    pages: usize,
}

impl Pages {
    fn new(pages: usize) -> Result<Self, String> {
        Ok(Self { at: map(pages * PAGE, MAP_PRIVATE)?, pages })
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: the mapping is this value's until it drops, and readable.
        unsafe { core::slice::from_raw_parts(self.at as *const u8, self.pages * PAGE) }
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as in `bytes`, and writable.
        unsafe { core::slice::from_raw_parts_mut(self.at as *mut u8, self.pages * PAGE) }
    }

    /// The words of the pages in `range`.
    fn words(&self, range: core::ops::Range<usize>) -> (*mut u64, core::ops::Range<usize>) {
        assert!(range.end <= self.pages);
        (self.at as *mut u64, range.start * WORDS..range.end * WORDS)
    }

    fn value(seed: u64, word: usize) -> u64 {
        (word as u64 ^ seed << 40).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1
    }

    fn fill(&self, range: core::ops::Range<usize>, seed: u64) {
        let (at, words) = self.words(range);
        for word in words {
            // SAFETY: `words` checked the range against the mapping.
            unsafe { at.add(word).write_volatile(Self::value(seed, word)) };
        }
    }

    fn check(&self, range: core::ops::Range<usize>, seed: u64, when: &str) -> Checked {
        let (at, mut words) = self.words(range);
        // SAFETY: `words` checked the range against the mapping.
        match words.find(|word| unsafe { at.add(*word).read_volatile() } != Self::value(seed, *word)) {
            None => Ok(()),
            Some(word) => Err(format!("{when}, page {} differs at word {}", word / WORDS, word % WORDS)),
        }
    }

    fn advise(&self, range: core::ops::Range<usize>, advice: u64) -> i64 {
        sc(MADVISE, &[self.at + (range.start * PAGE) as u64, (range.len() * PAGE) as u64, advice])
    }

    fn protect(&self, range: core::ops::Range<usize>, access: u64) -> Checked {
        let (at, bytes) = (self.at + (range.start * PAGE) as u64, (range.len() * PAGE) as u64);
        ok("mprotect", sc(MPROTECT, &[at, bytes, access])).map(|_| ())
    }

    fn page_out(&self) -> Checked {
        ok("MADV_PAGEOUT", self.advise(0..self.pages, MADV_PAGEOUT)).map(|_| ())
    }
}

impl Drop for Pages {
    fn drop(&mut self) {
        sc(MUNMAP, &[self.at, (self.pages * PAGE) as u64]);
    }
}

/// Who may turn swap on and off, what they may name, and what may not be done
/// to a device that is swap.
pub(super) fn requests() -> CaseResult {
    const PAGES: u32 = 64;
    let area = Area::new("swap-requests", PAGES)?;
    let path = area.node();
    as_user(A, || {
        refused("swapon as a user", swapon(&path, 0), EPERM)?;
        refused("swapoff as a user", swapoff(&path), EPERM)
    })?;
    refused("swapon with an unknown flag", swapon(&path, 0x8_0000), EINVAL)?;
    refused("swapon of a file", swapon(&area.file, 0), EINVAL)?;
    refused("swapon of /dev/null", swapon("/dev/null", 0), EINVAL)?;
    refused("swapon of a name that is not there", swapon(&area.dir.path("absent"), 0), ENOENT)?;
    refused("swapoff of a device that is not swap", swapoff(&path), EINVAL)?;
    {
        let mut data = area.device.data(true)?;
        refused("swapon of a device open for writing", swapon(&path, 0), EBUSY)?;
        write_at(&mut data, 0, &[0; PAGE])?;
        text("fsync", data.sync_all())?;
        drop(data);
        refused("swapon without a header", swapon(&path, 0), EINVAL)?;
        let mut data = area.device.data(true)?;
        write_at(&mut data, 0, &header(PAGES))?;
        text("fsync", data.sync_all())?;
        drop(data);
        refused("swapon of an area longer than its device", swapon(&path, 0), EINVAL)?;
        let mut data = area.device.data(true)?;
        write_at(&mut data, 0, &header(PAGES - 1))?;
        text("fsync", data.sync_all())?;
    }

    ok("chmod the area", chmod(&area.file, 0o644))?;
    refused("swapon of a file that others can read", swapon(&path, 0), EACCES)?;
    ok("chmod the area", chmod(&area.file, 0o600))?;
    let second = Loop::new()?;
    ok("LOOP_CONFIGURE", second.configure(&area.file, false, 0, NOTHING))?;
    refused("swapon while another device has the bytes", swapon(&path, 0), EBUSY)?;
    refused("swapon of a read-only device", swapon(&node(second.number), 0), EROFS)?;
    second.detach()?;

    area.turn_on(SWAP_FLAG_PREFER | 7)?;
    refused("give another device an area's bytes", second.configure(&area.file, false, 0, NOTHING), EBUSY)?;
    let shown = area.listed()?;
    let size = u64::from(PAGES - 1) * 4;
    want(shown == Some(("partition".to_string(), size, 0, 7)), format!("/proc/swaps shows {shown:?}"))?;
    refused("swapon of an area that is on", swapon(&path, 0), EBUSY)?;
    refused("open an area for writing", try_open(&path, O_WRONLY), EBUSY)?;
    refused("detach an area", request(area.device.fd, LOOP_CLR_FD, 0), EBUSY)?;
    let mut moved = NOTHING;
    moved.offset = PAGE as u64;
    let moved = request(area.device.fd, LOOP_SET_STATUS64, &mut moved as *mut Info as u64);
    refused("move an area's blocks", moved, EBUSY)?;
    let point = area.dir.path("m");
    ok("mkdir a mount point", super::mkdir(&point, 0o755))?;
    let mounted = mount(&path, &point, "breenfs", 0, "");
    if mounted == 0 {
        umount(&point, 0);
    }
    refused("mount an area", mounted, EBUSY)?;
    area.turn_off()?;
    refused("swapoff of an area that is off", swapoff(&path), EINVAL)?;

    for flags in [DISCARD | DISCARD_ONCE, DISCARD | DISCARD_PAGES | SWAP_FLAG_PREFER | 5] {
        area.turn_on(flags)?;
        area.turn_off()?;
    }
    written_elsewhere(&area.dir, &second)?;

    let image = area.dir.path("image");
    make_volume(&image)?;
    second.attach(&image)?;
    let volume = Mounted::disk(&node(second.number), point, 0)?;
    let answer = swapon(&node(second.number), 0);
    volume.unmount()?;
    refused("swapon of a mounted device", answer, EBUSY)?;
    second.detach()?;
    Ok(())
}

/// A tmpfs file that some descriptor but the device's can write, whatever its
/// mode is now, is not for swap.
fn written_elsewhere(dir: &Dir, device: &Loop) -> Checked {
    const PAGES: u32 = 16;
    let point = dir.path("tmp");
    ok("mkdir a mount point", super::mkdir(&point, 0o755))?;
    let scratch = Mounted::tmpfs(point, 0, "")?;
    let file = scratch.path("area");
    let create = OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&file);
    let mut early = text("create an area on a tmpfs", create)?;
    text("size the area", early.set_len(u64::from(PAGES) * PAGE as u64))?;
    write_at(&mut early, 0, &header(PAGES - 1))?;
    let path = node(device.number);

    device.attach(&file)?;
    refused("swapon while an earlier descriptor can write the file", swapon(&path, 0), EBUSY)?;
    device.detach()?;
    ok("LOOP_SET_FD", request(device.fd, LOOP_SET_FD, early.as_raw_fd() as u64))?;
    let shared = swapon(&path, 0);
    drop(early);
    let alone = swapon(&path, 0);
    let off = if alone == 0 || shared == 0 { swapoff(&path) } else { 0 };
    ok("LOOP_CLR_FD", request(device.fd, LOOP_CLR_FD, 0))?;
    refused("swapon while the caller's descriptor can write the file", shared, EBUSY)?;
    ok("swapon once it is closed", alone)?;
    ok("swapoff", off)?;
    scratch.unmount()
}

/// sysinfo(2)'s totalswap and freeswap, in KiB.
fn sysinfo() -> Result<(u64, u64), String> {
    // struct sysinfo: uptime, 3 loads, totalram, freeram, sharedram, bufferram,
    // then totalswap and freeswap, 8 bytes each. Its size is 112 bytes.
    let mut info = [0u64; 14];
    ok("sysinfo", sc(SYSINFO, &[info.as_mut_ptr() as u64]))?;
    let unit = info[13] & 0xffff_ffff;
    Ok((info[8] * unit / 1024, info[9] * unit / 1024))
}

/// The swap figures agree with an area that has `used` pages in use.
fn reported(area: &Area, used: usize) -> Checked {
    area.want_used(used, "with the pages out")?;
    let (_, size, ..) = area.listed()?.ok_or("the area is not listed")?;
    let free = size - (used * 4) as u64;
    let meminfo = (figure("/proc/meminfo", "SwapTotal")?, figure("/proc/meminfo", "SwapFree")?);
    want(meminfo == (size, free), format!("meminfo shows {meminfo:?}, not {:?}", (size, free)))?;
    want(sysinfo()? == meminfo, format!("sysinfo shows {:?} and meminfo {meminfo:?}", sysinfo()?))?;
    let own = swapped()?;
    want(own == used, format!("VmSwap is {own} pages, not {used}"))
}

pub(super) fn pages_out_and_in() -> CaseResult {
    const PAGES: usize = 1024;
    want(figure("/proc/meminfo", "SwapTotal")? == 0, "an area is on that this case did not turn on")?;
    let area = Area::new("swap-pages", 2 * PAGES as u32)?;
    area.turn_on(0)?;
    let out = figure("/proc/vmstat", "pswpout")?;
    let mut pages = Pages::new(PAGES)?;
    pages.fill(0..PAGES, 1);
    pages.page_out()?;
    reported(&area, PAGES)?;
    let out = figure("/proc/vmstat", "pswpout")? - out;
    want(out >= PAGES as u64, format!("pswpout grew by {out} for {PAGES} pages"))?;

    let back = figure("/proc/vmstat", "pswpin")?;
    pages.check(0..PAGES, 1, "read back")?;
    reported(&area, 0)?;
    let back = figure("/proc/vmstat", "pswpin")? - back;
    want(back >= PAGES as u64, format!("pswpin grew by {back} for {PAGES} pages"))?;

    // The kernel's own copies, out of pages in swap and into them.
    let copy = area.dir.path("copy");
    pages.fill(0..PAGES, 2);
    pages.page_out()?;
    text("write from pages in swap", std::fs::write(&copy, pages.bytes()))?;
    pages.check(0..PAGES, 2, "after a write from them")?;
    pages.fill(0..PAGES, 3);
    pages.page_out()?;
    let mut written = text("open the copy", File::open(&copy))?;
    text("read into pages in swap", written.read_exact(pages.bytes_mut()))?;
    pages.check(0..PAGES, 2, "after a read into them")?;

    pages.page_out()?;
    ok("MADV_DONTNEED", pages.advise(0..PAGES / 2, MADV_DONTNEED))?;
    area.want_used(PAGES / 2, "with half discarded")?;
    want(pages.bytes()[..PAGES / 2 * PAGE].iter().all(|byte| *byte == 0), "a discarded page is not zero")?;
    pages.check(PAGES / 2..PAGES, 2, "beside discarded pages")?;
    pages.page_out()?;
    drop(pages);
    area.want_used(0, "with the pages unmapped")?;

    let pages = Pages::new(3)?;
    pages.fill(0..3, 4);
    let middle = pages.at + PAGE as u64;
    let unmapped = sc(MUNMAP, &[middle, PAGE as u64]);
    let answer = pages.advise(0..3, MADV_PAGEOUT);
    // Before another mapping can get the address: `pages` unmaps it too.
    let filled = sc(MMAP, &[middle, PAGE as u64, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, u64::MAX, 0]);
    ok("munmap the middle page", unmapped)?;
    ok("map the middle page again", filled)?;
    refused("MADV_PAGEOUT across a gap", answer, ENOMEM)?;
    area.want_used(2, "with a page out on each side of a gap")?;
    pages.check(0..1, 4, "before a gap")?;
    pages.check(2..3, 4, "after a gap")?;
    drop(pages);

    let locked = Pages::new(2)?;
    ok("mlock", sc(MLOCK, &[locked.at, PAGE as u64]))?;
    refused("MADV_PAGEOUT of a locked page", locked.advise(0..2, MADV_PAGEOUT), EINVAL)?;
    area.turn_off()?;
    want(sysinfo()? == (0, 0), "sysinfo has swap with no area on")?;
    file_pages_out(&area.dir.path("mapped"))?;
    Ok(())
}

/// MADV_PAGEOUT writes a shared mapping's dirty pages to the file, with no swap
/// on. The file is a hole, and as on Debian 13, st_blocks counts its 32
/// blocks from the stores on, before anything is written.
fn file_pages_out(path: &str) -> Checked {
    let create = OpenOptions::new().read(true).write(true).create_new(true).open(path);
    let file = text("create a file to map", create)?;
    text("size the file", file.set_len(4 * PAGE as u64))?;
    let access = PROT_READ | PROT_WRITE;
    let at = ok("mmap the file", sc(MMAP, &[0, 4 * PAGE as u64, access, MAP_SHARED, file.as_raw_fd() as u64, 0]))?;
    let pages = Pages { at: at as u64, pages: 4 };
    let blocks = |expected: u64, when: &str| {
        let blocks = text("stat the file", file.metadata())?.blocks();
        want(blocks == expected, format!("the file has {blocks} blocks {when}, not {expected}"))
    };
    blocks(0, "as a hole")?;
    pages.fill(0..4, 5);
    blocks(32, "after the stores")?;
    pages.page_out()?;
    blocks(32, "with its pages out")?;
    pages.check(0..4, 5, "of the file")
}

/// Run `child` in a fork and `parent` here at the same time, and report both.
fn beside(child: impl FnOnce() -> Checked, parent: impl FnOnce() -> Checked) -> Checked {
    let fault = |what: &str| format!("{what} failed");
    let (r, w) = io::pipe().map_err(|_| fault("pipe"))?;
    match process::fork().map_err(|_| fault("fork"))? {
        ForkResult::Child => {
            let _ = io::close(r);
            let result = child();
            if let Err(message) = &result {
                let _ = io::write(w, message.as_bytes());
            }
            process::exit(if result.is_ok() { 0 } else { 1 })
        }
        ForkResult::Parent(id) => {
            let _ = io::close(w);
            let ours = parent();
            let message = read_all(r);
            let _ = io::close(r);
            let status = wait(id.raw() as i32)?;
            ours.map_err(|message| format!("the parent: {message}"))?;
            want(message.is_empty(), format!("the child: {}", String::from_utf8_lossy(&message)))?;
            want(status == 0, format!("the child ended with {}", status_text(status)))
        }
    }
}

pub(super) fn across_fork() -> CaseResult {
    const PAGES: usize = 512;
    let area = Area::new("swap-fork", 4 * PAGES as u32)?;
    area.turn_on(0)?;
    let pages = Pages::new(PAGES)?;
    pages.fill(0..PAGES, 1);
    pages.page_out()?;
    area.want_used(PAGES, "before the fork")?;
    // One changes the first half and the other the second, so each half of
    // each process is either its own data or the data from before the fork.
    let change = |mine: core::ops::Range<usize>, kept: core::ops::Range<usize>, seed: u64| -> Checked {
        pages.check(0..PAGES, 1, "after the fork")?;
        for round in 0..4 {
            pages.fill(mine.clone(), seed + round);
            pages.page_out()?;
            pages.check(mine.clone(), seed + round, "its own data")?;
            pages.check(kept.clone(), 1, "the data from before the fork")?;
        }
        Ok(())
    };
    beside(|| change(0..PAGES / 2, PAGES / 2..PAGES, 10), || change(PAGES / 2..PAGES, 0..PAGES / 2, 20))?;
    pages.check(0..PAGES / 2, 1, "after the child ended")?;
    drop(pages);
    area.want_used(0, "with both processes' pages gone")?;
    area.turn_off()?;
    Ok(())
}

/// mremap(2) takes the slots along; no page has to come back for it.
pub(super) fn moved() -> CaseResult {
    const PAGES: usize = 256;
    const MAYMOVE_FIXED: u64 = 3;
    let area = Area::new("swap-mremap", 3 * PAGES as u32)?;
    area.turn_on(0)?;
    let mut pages = Pages::new(PAGES)?;
    pages.fill(0..PAGES, 1);
    pages.page_out()?;
    area.want_used(PAGES, "before the move")?;
    let back = figure("/proc/vmstat", "pswpin")?;
    for (length, used) in [(2 * PAGES, PAGES), (PAGES / 2, PAGES / 2)] {
        let target = map(length * PAGE, MAP_PRIVATE)?;
        let old = (pages.pages * PAGE) as u64;
        pages.at = ok("mremap", sc(MREMAP, &[pages.at, old, (length * PAGE) as u64, MAYMOVE_FIXED, target]))? as u64;
        pages.pages = length;
        area.want_used(used, "after a move")?;
    }
    want(figure("/proc/vmstat", "pswpin")? == back, "a move read pages from swap")?;
    pages.check(0..PAGES / 2, 1, "after two moves")?;
    drop(pages);
    area.want_used(0, "with the pages unmapped")?;
    area.turn_off()?;
    Ok(())
}

/// A page both processes of a case have.
struct Shared(u64);

impl Shared {
    fn new() -> Result<Self, String> {
        map(PAGE, MAP_SHARED).map(Self)
    }

    fn word(&self, index: usize) -> &AtomicU32 {
        assert!(index < PAGE / 4);
        // SAFETY: the page stays mapped until this drops, and mmap cleared it.
        unsafe { &*(self.0 as *const AtomicU32).add(index) }
    }

    /// Wait until word `index` is not 0. False once `with`, the process at the
    /// other end, is no longer this one's parent.
    fn wait_as_child(&self, index: usize, with: u32) -> bool {
        while self.word(index).load(Ordering::Acquire) == 0 {
            if std::os::unix::process::parent_id() != with {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        true
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        sc(MUNMAP, &[self.0, PAGE as u64]);
    }
}

pub(super) fn off_brings_pages_back() -> CaseResult {
    const PAGES: usize = 1024;
    const READY: usize = 0;
    const OFF: usize = 1;
    const CHILD_WROTE: usize = 2;
    const PARENT_WROTE: usize = 3;
    let area = Area::new("swap-off", 3 * PAGES as u32)?;
    area.turn_on(0)?;
    let (pages, shared) = (Pages::new(PAGES)?, Shared::new()?);
    pages.fill(0..PAGES, 1);
    pages.page_out()?;
    let parent = std::process::id();
    beside(
        || {
            pages.fill(0..PAGES / 2, 2);
            // The parent has these too. One that comes back while it may not be
            // written is still the child's own once it may.
            pages.protect(PAGES / 2..PAGES, PROT_READ)?;
            pages.page_out()?;
            shared.word(READY).store(1, Ordering::Release);
            // Reads and more trips to swap go on while the area is emptied.
            while shared.word(OFF).load(Ordering::Acquire) == 0 {
                want(std::os::unix::process::parent_id() == parent, "the parent ended")?;
                pages.check(0..PAGES / 2, 2, "during swapoff, its own data")?;
                pages.check(PAGES / 2..PAGES, 1, "during swapoff, the data from before the fork")?;
                pages.page_out()?;
            }
            want(swapped()? == 0, "the child has pages in swap after swapoff")?;
            pages.check(0..PAGES / 2, 2, "after swapoff, its own data")?;
            pages.check(PAGES / 2..PAGES, 1, "after swapoff, the data from before the fork")?;
            pages.protect(PAGES / 2..PAGES, PROT_READ | PROT_WRITE)?;
            pages.fill(0..PAGES, 3);
            shared.word(CHILD_WROTE).store(1, Ordering::Release);
            want(shared.wait_as_child(PARENT_WROTE, parent), "the parent ended")?;
            pages.check(0..PAGES, 3, "after the parent wrote, its own data")
        },
        || {
            while shared.word(READY).load(Ordering::Acquire) == 0 {
                if case_ms_left() < 5000 {
                    shared.word(OFF).store(1, Ordering::Release);
                    return Err("the child was not ready in time".to_string());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let (used, own) = (area.used()?, swapped()?);
            let off = area.turn_off();
            shared.word(OFF).store(1, Ordering::Release);
            // The child waits for PARENT_WROTE, so no failure returns before it.
            let before = format!("before swapoff, {own} pages of {used} in use were the parent's");
            let mut result = want(own == PAGES && used >= PAGES, before)
                .and(off)
                .and_then(|()| want(swapped()? == 0, "the parent has pages in swap after swapoff"));
            while result.is_ok() && shared.word(CHILD_WROTE).load(Ordering::Acquire) == 0 {
                result = want(case_ms_left() >= 5000, "the child did not write in time");
                std::thread::sleep(Duration::from_millis(1));
            }
            let result = result.and_then(|()| pages.check(0..PAGES, 1, "after swapoff and the child's writes"));
            pages.fill(0..PAGES, 4);
            shared.word(PARENT_WROTE).store(1, Ordering::Release);
            result
        },
    )?;
    area.device.detach()?;
    Ok(())
}

/// Processes that fill memory with locked pages, which cannot go to swap.
struct Fillers {
    ids: Vec<i32>,
    shared: Shared,
}

impl Fillers {
    const GO: usize = 0;
    const FULL: usize = 1;
    const END: usize = 2;

    /// Start `count` of them. They wait for `go`, so that the case can make
    /// its pages after the forks: a page two processes share stays in memory.
    fn start(count: usize) -> Result<Self, String> {
        let mut fillers = Self { ids: Vec::new(), shared: Shared::new()? };
        let parent = std::process::id();
        for _ in 0..count {
            match process::fork().map_err(|_| "fork failed")? {
                ForkResult::Child => {
                    let filled = Self::fill(&fillers.shared, parent);
                    process::exit(if filled.is_ok() { 0 } else { 1 })
                }
                ForkResult::Parent(id) => fillers.ids.push(id.raw() as i32),
            }
        }
        Ok(fillers)
    }

    fn fill(shared: &Shared, parent: u32) -> Checked {
        const NEAR: u64 = 4 << 20;
        // If memory does run out, one of these is what ends.
        text("oom_score_adj", std::fs::write("/proc/self/oom_score_adj", "1000"))?;
        if !shared.wait_as_child(Self::GO, parent) {
            return Ok(());
        }
        while shared.word(Self::FULL).load(Ordering::Acquire) == 0 && std::os::unix::process::parent_id() == parent {
            // Large steps, then small ones from 4 GiB free, so that the case
            // can end them while there is some left.
            let near = figure("/proc/meminfo", "MemFree")? < NEAR;
            let bytes = if near { 4 << 20 } else { 64 << 20 };
            let locked = map(bytes, MAP_PRIVATE).is_ok_and(|at| sc(MLOCK, &[at, bytes as u64]) == 0);
            if near || !locked {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        shared.wait_as_child(Self::END, parent);
        Ok(())
    }

    fn say(&self, what: usize) {
        self.shared.word(what).store(1, Ordering::Release);
    }
}

impl Drop for Fillers {
    fn drop(&mut self) {
        for id in &self.ids {
            super::kill(*id, SIGKILL);
        }
        for id in &self.ids {
            let _ = wait(*id);
        }
    }
}

pub(super) fn under_pressure() -> CaseResult {
    const PAGES: usize = 4096;
    /// Enough to show that pages went, and came back, by themselves.
    const ENOUGH: usize = 256;
    // Other processes' pages go too, so the area is as large as the file can
    // safely be. statfs(2): f_bavail, in blocks of f_bsize.
    let mut home = [0u64; 16];
    ok("statfs /home", sc(super::nr::STATFS, &[cpath("/home").as_ptr() as u64, home.as_mut_ptr() as u64]))?;
    let space = (home[4] * home[1] / 2 / PAGE as u64).min(65536) as u32;
    want(space as usize > 2 * PAGES, format!("/home has room for an area of only {space} pages"))?;
    let area = Area::new("swap-pressure", space)?;
    area.turn_on(0)?;
    let fillers = Fillers::start(4)?;
    let pages = Pages::new(PAGES)?;
    pages.fill(0..PAGES, 1);
    fillers.say(Fillers::GO);
    let gone = loop {
        let gone = swapped()?;
        if gone >= ENOUGH || case_ms_left() < 25_000 {
            break gone;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    fillers.say(Fillers::FULL);
    let (free, used) = (figure("/proc/meminfo", "MemFree")?, area.used()?);
    want(gone >= ENOUGH, format!("{gone} of the case's pages went to swap; MemFree {free} kB, {used} of {space} slots used"))?;
    pages.check(0..PAGES, 1, "with memory full")?;
    for seed in 2..4 {
        pages.fill(0..PAGES, seed);
        pages.page_out()?;
        pages.check(0..PAGES, seed, "changed with memory full")?;
    }
    fillers.say(Fillers::END);
    drop(fillers);
    pages.page_out()?;
    area.turn_off()?;
    pages.check(0..PAGES, 3, "after swapoff")?;
    Ok(())
}

/// Fill memory with locked pages, down to the last few. Large steps first.
fn lock_what_there_is() {
    for bytes in [64 << 20, 4 << 20, 64 << 10] {
        while map(bytes, MAP_PRIVATE).is_ok_and(|at| sc(MLOCK, &[at, bytes as u64]) == 0) {}
    }
}

/// Write to one page after another, without end.
fn take_pages() -> ! {
    loop {
        if let Ok(at) = map(64 << 20, MAP_PRIVATE) {
            touch(at, 64 << 20);
        }
    }
}

fn touch(at: u64, bytes: usize) {
    for page in (0..bytes).step_by(PAGE) {
        // SAFETY: the pages are the caller's own mapping.
        unsafe { ((at + page as u64) as *mut u64).write_volatile(1) };
    }
}

/// Grow the stack by `left` times about a page.
#[inline(never)]
fn deepen(left: usize) -> u8 {
    let frame = std::hint::black_box([left as u8; PAGE]);
    if left == 0 { frame[0] } else { deepen(left - 1) ^ frame[left % PAGE] }
}

pub(super) fn out_of_memory() -> CaseResult {
    const COPIED: usize = 16 << 20;
    const STOP: usize = 0;
    const COUNT: usize = 1;
    const READ_ALL: u64 = 3;
    // getrlimit(2). With swap there can be memory for all the frames of `deepen`,
    // whatever limit the suite's own starter gave it.
    const RLIMIT_STACK: u64 = 3;
    const STACK: [u64; 2] = [32 << 20; 2];
    let score = || -> Result<u64, String> {
        let line = text("oom_score", std::fs::read_to_string("/proc/self/oom_score"))?;
        line.trim_end_matches('\n').parse().map_err(|_| format!("oom_score reads {line:?}"))
    };
    let counter = Shared::new()?;
    let parent = std::process::id();
    let bystander = match process::fork()? {
        ForkResult::Child => {
            while std::os::unix::process::parent_id() == parent && counter.word(STOP).load(Ordering::Acquire) == 0 {
                counter.word(COUNT).fetch_add(1, Ordering::AcqRel);
                std::thread::sleep(Duration::from_millis(1));
            }
            process::exit(7)
        }
        ForkResult::Parent(id) => id.raw() as i32,
    };
    // Pages that a child gets a copy of when it writes to them.
    let copied = map(COPIED, MAP_PRIVATE)?;
    touch(copied, COPIED);
    let before = figure("/proc/vmstat", "oom_kill")?;
    // What each child does once memory is full.
    let last: [(&str, &dyn Fn()); 3] = [
        ("writes to new pages", &|| ()),
        ("writes to pages it shares", &|| touch(copied, COPIED)),
        ("grows its stack", &|| {
            std::hint::black_box(deepen(1500));
        }),
    ];
    for (what, act) in last {
        let child = match process::fork()? {
            ForkResult::Child => {
                // The number by proc_pid_oom_score(5): 666 for a process of no
                // size, and 2/3 of each thousandth that is added.
                let steps = [("0", 666..=1000), ("300", 866..=1200), ("-1000", 0..=0), ("0", 666..=1000)];
                let right = steps.into_iter().all(|(adj, range)| {
                    std::fs::write("/proc/self/oom_score_adj", adj).is_ok() && score().is_ok_and(|score| range.contains(&score))
                });
                if !right || sc(PRLIMIT64, &[0, RLIMIT_STACK, STACK.as_ptr() as u64, 0]) != 0 {
                    process::exit(3)
                }
                lock_what_there_is();
                act();
                take_pages()
            }
            ForkResult::Parent(id) => id.raw() as i32,
        };
        let status = wait(child)?;
        want(status & 0x7f == SIGKILL as i32, format!("a child that {what}: {}", status_text(status)))?;
        let mut log = vec![0; 1 << 20];
        let length = sc(SYSLOG, &[READ_ALL, log.as_mut_ptr() as u64, log.len() as u64]);
        ok("syslog", length)?;
        let log = String::from_utf8_lossy(&log[..length as usize]);
        want(log.contains(&format!("Out of memory: Killed process {child} (")), format!("the kernel log does not name the child that {what}"))?;
        let count = counter.word(COUNT).load(Ordering::Acquire);
        while counter.word(COUNT).load(Ordering::Acquire) == count {
            want(case_ms_left() > 1000, "another process does not go on")?;
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    sc(MUNMAP, &[copied, COPIED as u64]);
    counter.word(STOP).store(1, Ordering::Release);
    let status = wait(bystander)?;
    want(status == 7 << 8, format!("another process: {}", status_text(status)))?;
    let after = figure("/proc/vmstat", "oom_kill")?;
    want(after - before == 3, format!("oom_kill went from {before} to {after}"))?;
    Ok(())
}

/// What a process calls over and over while memory is full.
type Calls = fn(&Dir) -> std_io::Result<()>;

fn files(dir: &Dir) -> std_io::Result<()> {
    let (path, bytes) = (dir.path("file"), [0x5a; 16 * PAGE]);
    std::fs::read("/proc/self/status")?;
    std::fs::write(&path, bytes)?;
    let same = std::fs::read(&path)? == bytes;
    std::fs::remove_file(&path)?;
    if same { Ok(()) } else { Err(std_io::Error::other("a file has other bytes")) }
}

fn programs(_: &Dir) -> std_io::Result<()> {
    // One that finds no page for its memory ends by a signal, and says so.
    let status = Command::new("/bin/true").status()?;
    match status.code() {
        Some(code) if code != 0 => Err(std_io::Error::other(format!("/bin/true gave {code}"))),
        _ => Ok(()),
    }
}

fn logs(_: &Dir) -> std_io::Result<()> {
    const READ_ALL: u64 = 3;
    OpenOptions::new().write(true).open("/dev/kmsg")?.write_all(b"suite-users: memory is full\n")?;
    let mut log = [0u8; 4 * PAGE];
    let length = sc(SYSLOG, &[READ_ALL, log.as_mut_ptr() as u64, log.len() as u64]);
    if length < 0 { Err(std_io::Error::from_raw_os_error(-length as i32)) } else { Ok(()) }
}

fn sockets(_: &Dir) -> std_io::Result<()> {
    fn send(mut from: impl Write, mut to: impl Read) -> std_io::Result<()> {
        let mut got = [0; 2 * PAGE];
        from.write_all(&[0x5a; 2 * PAGE])?;
        to.read_exact(&mut got)?;
        if got == [0x5a; 2 * PAGE] { Ok(()) } else { Err(std_io::Error::other("a socket has other bytes")) }
    }
    let (one, other) = UnixStream::pair()?;
    send(&one, &other)?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let one = TcpStream::connect(listener.local_addr()?)?;
    let (other, _) = listener.accept()?;
    send(&one, &other)?;
    send(&other, &one)
}

/// The processes that make those calls. Each is exempt from being ended.
struct Callers<'a> {
    ids: Vec<i32>,
    shared: &'a Shared,
}

impl<'a> Callers<'a> {
    const ALL: [(&'static str, Calls); 4] = [("files", files), ("programs", programs), ("logs", logs), ("sockets", sockets)];
    const STOP: usize = 0;
    /// The rounds of each, and what ended it: an errno, or -1.
    const ROUNDS: usize = 1;
    const ERRORS: usize = 5;

    fn start(shared: &'a Shared, dir: &Dir) -> Result<Self, String> {
        let mut callers = Self { ids: Vec::new(), shared };
        let parent = std::process::id();
        for (at, (_, calls)) in Self::ALL.into_iter().enumerate() {
            match process::fork().map_err(|_| "fork failed")? {
                ForkResult::Child => {
                    let mut result = std::fs::write("/proc/self/oom_score_adj", "-1000");
                    while result.is_ok() && shared.word(Self::STOP).load(Ordering::Acquire) == 0
                        && std::os::unix::process::parent_id() == parent
                    {
                        result = calls(dir);
                        shared.word(Self::ROUNDS + at).fetch_add(1, Ordering::AcqRel);
                        // Each round leaves a port in TIME-WAIT, or a line in the log.
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    if let Err(error) = &result {
                        let error = error.raw_os_error().unwrap_or(-1);
                        shared.word(Self::ERRORS + at).store(error as u32, Ordering::Release);
                    }
                    process::exit(if result.is_ok() { 0 } else { 1 })
                }
                ForkResult::Parent(id) => callers.ids.push(id.raw() as i32),
            }
        }
        Ok(callers)
    }

    /// Wait until each has made its calls twice more, the first time perhaps with
    /// calls that began before this.
    fn go_on(&self, when: &str) -> Checked {
        let rounds = |at| self.shared.word(Self::ROUNDS + at).load(Ordering::Acquire);
        for (at, (what, _)) in Self::ALL.into_iter().enumerate() {
            let before = rounds(at);
            while rounds(at).wrapping_sub(before) < 2 {
                let error = self.shared.word(Self::ERRORS + at).load(Ordering::Acquire) as i32;
                want(error == 0, format!("{when}, the calls for {what} gave errno {error}"))?;
                want(case_ms_left() > 1000, format!("{when}, the calls for {what} do not come back"))?;
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        Ok(())
    }
}

impl Drop for Callers<'_> {
    fn drop(&mut self) {
        self.shared.word(Self::STOP).store(1, Ordering::Release);
        for id in &self.ids {
            super::kill(*id, SIGKILL);
            let _ = wait(*id);
        }
    }
}

pub(super) fn calls_in_full_memory() -> CaseResult {
    let area = Area::new("full-memory", 16_384)?;
    let shared = Shared::new()?;
    let callers = Callers::start(&shared, &area.dir)?;
    for (swap, times) in [("before the area is on", 2), ("with swap in a file", 1)] {
        for _ in 0..times {
            let child = match process::fork()? {
                ForkResult::Child => {
                    if std::fs::write("/proc/self/oom_score_adj", "1000").is_err() {
                        process::exit(3)
                    }
                    take_pages()
                }
                ForkResult::Parent(id) => id.raw() as i32,
            };
            let status = wait(child)?;
            want(status & 0x7f == SIGKILL as i32, format!("{swap}, the child that fills memory: {}", status_text(status)))?;
            callers.go_on(swap)?;
        }
        if !area.on.get() {
            area.turn_on(0)?;
        }
    }
    drop(callers);
    area.turn_off()?;
    Ok(())
}
