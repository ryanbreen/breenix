//! mremap(2) for the memory suite: shrink, grow, and move, and what a moved
//! mapping takes along. The expectations are the manual pages'. Each was also
//! read from a run of these cases on Linux, except what `limits` says of
//! mlockall and of memory without access, and `refusals` of a second mapping
//! over the first.
use super::*;

const MAYMOVE: u64 = 1;
const FIXED: u64 = 2;
const DONTUNMAP: u64 = 4;
const EFAULT: i64 = 14;
const RMID: u64 = 0;

#[cfg(target_arch = "x86_64")]
mod call {
    pub const MREMAP: u64 = 25;
    pub const SHMGET: u64 = 29;
    pub const SHMAT: u64 = 30;
    pub const SHMCTL: u64 = 31;
    pub const SHMDT: u64 = 67;
}
#[cfg(target_arch = "aarch64")]
mod call {
    pub const MREMAP: u64 = 216;
    pub const SHMGET: u64 = 194;
    pub const SHMCTL: u64 = 195;
    pub const SHMAT: u64 = 196;
    pub const SHMDT: u64 = 197;
}

fn remap(p: *mut u8, old: usize, new: usize, flags: u64, target: *mut u8) -> i64 {
    sc(call::MREMAP, &[p as u64, old as u64, new as u64, flags, target as u64])
}

/// mremap, which must succeed: where the mapping is now.
fn remapped(what: &str, p: *mut u8, old: usize, new: usize, flags: u64, target: *mut u8) -> Result<*mut u8, CaseError> {
    // Linux takes an address given with MREMAP_DONTUNMAP alone for a wish, and checks it.
    let target = if flags & FIXED != 0 { target } else { core::ptr::null_mut() };
    let r = remap(p, old, new, flags, target);
    if is_err(r) { return err(format!("{what} failed with {}", errname(-r))); }
    let to = r as u64 as *mut u8;
    if flags & FIXED != 0 && to != target { return err(format!("{what} returned {to:p}, not {target:p}")); }
    Ok(to)
}

/// `pages` pages of address space of the case's own, mapped with no access, so
/// that a mapping made in it with MAP_FIXED has room only where the case says.
fn arena(pages: usize) -> Result<*mut u8, CaseError> { map(0, pages * PAGE, PROT_NONE, PRIVATE, -1) }

/// Map `pages` pages at page `page` of the arena.
fn place(arena: *mut u8, page: usize, pages: usize, flags: i32, fd: i32) -> Result<*mut u8, CaseError> {
    map(at(arena, page * PAGE) as u64, pages * PAGE, RW, flags | MAP_FIXED, fd)
}

pub(super) fn in_place() -> CaseResult {
    catch_faults()?;
    let room = arena(16)?;
    let p = place(room, 0, 6, PRIVATE, -1)?;
    fill(p, 6 * PAGE, 1);
    let same = remapped("mremap to the same size", p, 6 * PAGE, 6 * PAGE, 0, p)?;
    let small = remapped("a shrink to 2 pages", p, 6 * PAGE, PAGE + 1, 0, p)?;
    check(same == p && small == p, "a mapping that keeps its size or shrinks moved")?;
    load_faults("a load past a shrunk mapping", at(p, 2 * PAGE), SIGSEGV, &[SEGV_MAPERR])?;
    let grown = remapped("growth over free addresses", p, 2 * PAGE, 5 * PAGE, 0, p)?;
    check(grown == p, "a mapping with room to grow moved without MREMAP_MAYMOVE")?;
    want_pattern(p, 2 * PAGE, 1, "after it shrank and grew")?;
    want_bytes(at(p, 2 * PAGE), 3 * PAGE, 0, "the part a mapping grew by")?;
    fill(p, 5 * PAGE, 2);
    // Page 6 on is the arena's.
    want_err("growth into another mapping without MREMAP_MAYMOVE", remap(p, 5 * PAGE, 8 * PAGE, 0, p), ENOMEM)?;
    want_err("growth of a mapping's middle without MREMAP_MAYMOVE", remap(p, 2 * PAGE, 3 * PAGE, 0, p), ENOMEM)?;
    want_pattern(p, 5 * PAGE, 2, "after two refusals")?;
    // Pieces of one mapping are one mapping again.
    protect(at(p, PAGE), PAGE, PROT_READ)?;
    protect(at(p, PAGE), PAGE, RW)?;
    remapped("growth after mprotect cut the mapping and joined it", p, 5 * PAGE, 6 * PAGE, 0, p)?;
    want_pattern(p, 5 * PAGE, 2, "after mprotect and growth")?;
    // A shrink may reach over the mappings after the first.
    place(room, 6, 2, PRIVATE, -1)?;
    remapped("a shrink over two mappings", p, 8 * PAGE, PAGE, 0, p)?;
    want_pattern(p, PAGE, 2, "the page that a shrink leaves")?;
    load_faults("a load past it", at(p, PAGE), SIGSEGV, &[SEGV_MAPERR])
}

pub(super) fn moves() -> CaseResult {
    const LEN: usize = 256 * PAGE;
    catch_faults()?;
    let room = arena(1024)?;
    let p = place(room, 0, 256, PRIVATE, -1)?;
    fill(p, LEN, 3);
    protect(p, PAGE, PROT_READ)?;
    want_err("a range over two mappings", remap(p, LEN, 2 * LEN, MAYMOVE, p), EFAULT)?;
    protect(p, PAGE, RW)?;
    resident()?;
    let before = resident()?;
    let q = remapped("growth with MREMAP_MAYMOVE", p, LEN, 2 * LEN, MAYMOVE, p)?;
    check(q != p, "a mapping without room to grow did not move")?;
    let after = resident()?;
    check((after - before).abs() < 16, &format!("a move changed the resident pages from {before} to {after}"))?;
    want_pattern(q, LEN, 3, "a mapping that moved")?;
    want_bytes(at(q, LEN), LEN, 0, "the part it grew by")?;
    load_faults("a load where it was", p, SIGSEGV, &[SEGV_MAPERR])?;
    load_faults("a load where its end was", at(p, LEN - 1), SIGSEGV, &[SEGV_MAPERR])?;

    // The middle of a mapping, and to an address that a mapping has.
    let to = at(room, 512 * PAGE);
    remapped("MREMAP_FIXED", at(q, 8 * PAGE), 16 * PAGE, 12 * PAGE, MAYMOVE | FIXED, to)?;
    for off in 0..12 * PAGE {
        let (got, want) = (peek(at(to, off)), pat(8 * PAGE + off, 3));
        check(got == want, &format!("byte {off} of the moved middle reads {got:#04x}, not {want:#04x}"))?;
    }
    want_pattern(q, 8 * PAGE, 3, "before the moved middle")?;
    load_faults("a load where the middle was", at(q, 8 * PAGE), SIGSEGV, &[SEGV_MAPERR])?;
    load_faults("a load where the part left out was", at(q, 23 * PAGE), SIGSEGV, &[SEGV_MAPERR])?;
    load_faults("a load past the new mapping", at(to, 12 * PAGE), SIGSEGV, &[SEGV_ACCERR])?;
    // The protection goes along.
    protect(to, PAGE, PROT_READ)?;
    let back = remapped("a move of a read-only page", to, PAGE, PAGE, MAYMOVE | FIXED, at(q, 8 * PAGE))?;
    store_faults("a store to a read-only page that moved", back, SEGV_ACCERR)
}

pub(super) fn keeps_old() -> CaseResult {
    let len = 8 * PAGE;
    let p = anon(len)?;
    fill(p, len, 4);
    let q = remapped("MREMAP_DONTUNMAP", p, len, len, MAYMOVE | DONTUNMAP, p)?;
    want_pattern(q, len, 4, "the new mapping")?;
    want_bytes(p, len, 0, "the old mapping")?;
    fill(p, len, 5);
    want_pattern(q, len, 4, "the new mapping after a store to the old one")?;

    // Shared pages are in both.
    let p = map(0, len, RW, SHARED, -1)?;
    fill(p, len, 6);
    let q = remapped("MREMAP_DONTUNMAP of shared memory", p, len, len, MAYMOVE | DONTUNMAP, p)?;
    want_pattern(q, len, 6, "the new shared mapping")?;
    fill(q, len, 7);
    want_pattern(p, len, 7, "the old shared mapping after a store to the new one")?;

    // A private file mapping reads its file again.
    let mut bytes = vec![0u8; len];
    for (off, byte) in bytes.iter_mut().enumerate() { *byte = pat(off, 8); }
    let file = TempFile::new("mremap-keep", &bytes)?;
    let p = map(0, len, RW, MAP_PRIVATE, file.fd)?;
    fill(p, 2 * PAGE, 9);
    let q = remapped("MREMAP_DONTUNMAP of a private file mapping", p, len, len, MAYMOVE | DONTUNMAP, p)?;
    want_pattern(q, 2 * PAGE, 9, "the private pages in the new mapping")?;
    want_pattern(p, len, 8, "the old file mapping")
}

pub(super) fn after_fork() -> CaseResult {
    let len = 32 * PAGE;
    let p = anon(len)?;
    fill(p, len, 10);
    let mut child = Child::start(|| {
        let q = remap(p, len, 2 * len, MAYMOVE | DONTUNMAP, p);
        if q != -EINVAL { return 1; }
        let q = remap(p, len, 2 * len, MAYMOVE, p);
        if is_err(q) { return 2; }
        let q = q as u64 as *mut u8;
        if pattern_gap(q, len, 10).is_some() { return 3; }
        fill(q, len, 11);
        if pattern_gap(q, len, 11).is_some() { 4 } else { 0 }
    })?;
    // The parent moves its side of the same pages meanwhile.
    let q = remapped("a move of pages shared since a fork", p, len, len + PAGE, MAYMOVE | FIXED, arena(33)?)?;
    fill(q, 4 * PAGE, 12);
    child.finish("the child", &[
        "MREMAP_DONTUNMAP with another size was not refused with EINVAL",
        "the child's move failed",
        "the child's moved pages are not the ones from before the fork",
        "the child's stores to its moved pages did not hold",
    ])?;
    want_pattern(q, 4 * PAGE, 12, "the parent's stores")?;
    for off in 4 * PAGE..len { check(peek(at(q, off)) == pat(off, 10), "the child's stores reached the parent")?; }
    Ok(())
}

pub(super) fn files() -> CaseResult {
    catch_faults()?;
    let len = 8 * PAGE;
    let mut bytes = vec![0u8; len];
    for (off, byte) in bytes.iter_mut().enumerate() { *byte = pat(off, 13); }
    let file = TempFile::new("mremap", &bytes)?;
    let room = arena(64)?;
    let p = place(room, 0, 2, MAP_SHARED, file.fd)?;
    want_pattern(p, 2 * PAGE, 13, "the first two pages of the file")?;
    let q = remapped("growth of a file mapping", p, 2 * PAGE, 12 * PAGE, MAYMOVE, p)?;
    want_pattern(q, len, 13, "the file through the grown mapping")?;
    load_faults("a load past the end of the file", at(q, len), SIGBUS, BUS_PAST_EOF)?;
    poke(at(q, 5 * PAGE), 0xa5);
    zero("msync", msync(q, len, MS_SYNC))?;
    check(pread_n(file.fd, 1, 5 * PAGE as u64)? == [0xa5], "a store to a moved shared mapping is not in the file")?;
    poke(at(q, 5 * PAGE), pat(5 * PAGE, 13));

    // The middle of a private mapping, whose changed page goes along.
    let p = map(0, len, RW, MAP_PRIVATE, file.fd)?;
    poke(at(p, 3 * PAGE), 0x5a);
    let to = remapped("a move of a file mapping's middle", at(p, 2 * PAGE), 4 * PAGE, 4 * PAGE, MAYMOVE | FIXED, at(room, 32 * PAGE))?;
    check(peek(at(to, PAGE)) == 0x5a, "a private file mapping lost its change when it moved")?;
    for page in [0, 2, 3] {
        let off = page * PAGE + 7;
        check(peek(at(to, off)) == pat(2 * PAGE + off, 13), &format!("page {page} of the moved part is not the file's"))?;
    }
    want_pattern(p, 2 * PAGE, 13, "before the moved part")?;
    check(peek(at(p, 6 * PAGE)) == pat(6 * PAGE, 13), "after the moved part the file's page is another")?;
    // Truncation still finds the mapping where it is.
    zero("ftruncate", sc(nr::FTRUNCATE, &[file.fd as u64, 3 * PAGE as u64]))?;
    load_faults("a load of a page cut from the file", at(to, 2 * PAGE), SIGBUS, BUS_PAST_EOF)?;
    loads("a page the file still has", to, Some(pat(2 * PAGE, 13)))
}

pub(super) fn shared_memory() -> CaseResult {
    catch_faults()?;
    let len = 4 * PAGE;
    let p = map(0, len, RW, SHARED, -1)?;
    fill(p, len, 14);
    let mut child = Child::start(|| {
        let q = remap(p, len, len, MAYMOVE | FIXED, match arena(4) { Ok(p) => p, Err(_) => return 1 });
        if is_err(q) { return 1; }
        let q = q as u64 as *mut u8;
        if pattern_gap(q, len, 14).is_some() { return 2; }
        fill(q, len, 15);
        0
    })?;
    child.finish("the child", &["the child's move failed", "the child's moved pages are not the shared ones"])?;
    want_pattern(p, len, 15, "shared memory after the child moved its mapping and stored")?;
    let second = remapped("a second mapping, with old_size 0", at(p, PAGE), 0, 2 * PAGE, MAYMOVE, p)?;
    poke(second, 0x77);
    check(peek(at(p, PAGE)) == 0x77, "a store to the second mapping is not in the first")?;
    want_err("old_size 0 of private memory", remap(anon(PAGE)?, 0, PAGE, MAYMOVE, p), EINVAL)?;
    let q = remapped("growth of shared memory", p, len, 2 * len, MAYMOVE, p)?;
    load_faults("a load past what the shared memory had", at(q, len), SIGBUS, BUS_PAST_EOF)?;

    // A System V segment is detached at the address it moved to.
    let id = sc(call::SHMGET, &[0, len as u64, 0o600 | 0o1000]);
    if is_err(id) { return err(format!("shmget failed with {}", errname(-id))); }
    let p = sc(call::SHMAT, &[id as u64, 0, 0]);
    zero("shmctl(IPC_RMID)", sc(call::SHMCTL, &[id as u64, RMID, 0]))?;
    if is_err(p) { return err(format!("shmat failed with {}", errname(-p))); }
    let p = p as u64 as *mut u8;
    fill(p, len, 16);
    let q = remapped("a move of a segment", p, len, len, MAYMOVE | FIXED, arena(4)?)?;
    want_pattern(q, len, 16, "the moved segment")?;
    want_err("shmdt of the old address", sc(call::SHMDT, &[p as u64]), EINVAL)?;
    zero("shmdt of the new address", sc(call::SHMDT, &[q as u64]))?;
    load_faults("a load after it", q, SIGSEGV, &[SEGV_MAPERR])
}

pub(super) fn limits() -> CaseResult {
    let len = 8 * PAGE;
    let p = anon(len)?;
    zero("mlock", mlock(p, len))?;
    let locked = locked_kb()?;
    let q = remapped("a move of locked memory", p, len, 2 * len, MAYMOVE | FIXED, arena(16)?)?;
    let now = locked_kb()?;
    check(now == locked + 32, &format!("VmLck went from {locked} to {now} kB when 32 kB of locked memory became 64"))?;
    let mut present = [0u8; 16];
    zero("mincore", mincore(q, 2 * len, &mut present))?;
    check(present.iter().all(|page| page & 1 == 1), "a page that locked memory grew by is not resident")?;
    unmap(q, 2 * len)?;
    check(locked_kb()? == locked - 32, "memory that moved is still locked after munmap")?;

    // Locked memory without access grows, and is unmapped like any other.
    let p = anon(PAGE)?;
    fill(p, PAGE, 17);
    zero("mlock of one page", mlock(p, PAGE))?;
    protect(p, PAGE, PROT_NONE)?;
    let q = remapped("growth of a locked page without access", p, PAGE, 3 * PAGE, MAYMOVE | FIXED, arena(3)?)?;
    protect(q, PAGE, PROT_READ)?;
    want_pattern(q, PAGE, 17, "the locked page after its growth")?;
    unmap(q, 3 * PAGE)?;

    let p = anon(len)?;
    fill(p, len, 17);
    let why = [
        "setrlimit failed", "a pure move over RLIMIT_AS was refused", "growth over RLIMIT_AS was not ENOMEM",
        "growth of locked memory over RLIMIT_MEMLOCK was not EAGAIN", "a refused call changed the mapping",
    ];
    Child::start(|| {
        let target = match arena(8) { Ok(p) => p, Err(_) => return 1 };
        if set_limit(RLIMIT_AS, 1 << 20, 1 << 20) != 0 { return 1; }
        let q = remap(p, len, len, MAYMOVE | FIXED, target);
        if is_err(q) { return 2; }
        let q = q as u64 as *mut u8;
        if remap(q, len, 64 << 20, MAYMOVE, q) != -ENOMEM { return 3; }
        if pattern_gap(q, len, 17).is_some() { 5 } else { 0 }
    })?.finish("the child", &why)?;
    Child::start(|| {
        if mlock(p, len) != 0 || set_limit(RLIMIT_MEMLOCK, len as u64, len as u64) != 0 { return 1; }
        if sc(nr::SETUID, &[USER_A as u64]) != 0 { return 1; }
        if remap(p, len, 2 * len, MAYMOVE, p) != -EAGAIN { return 4; }
        if pattern_gap(p, len, 17).is_some() { 5 } else { 0 }
    })?.finish("the child", &why)?;

    // After mlockall(MCL_FUTURE) the part that an unlocked mapping gains is
    // locked, resident, and counted. The limit has room for one growth.
    let p = anon(len)?;
    fill(p, len, 17);
    Child::start(|| {
        if mlockall(MCL_FUTURE) != 0 || set_limit(RLIMIT_MEMLOCK, len as u64, len as u64) != 0 { return 1; }
        if sc(nr::SETUID, &[USER_A as u64]) != 0 { return 1; }
        let q = remap(p, len, 2 * len, MAYMOVE, p);
        if is_err(q) { return 2; }
        let q = q as u64 as *mut u8;
        let mut present = [0u8; 8];
        if mincore(at(q, len), len, &mut present) != 0 || present.iter().any(|page| page & 1 == 0) { return 3; }
        if remap(q, 2 * len, 3 * len, MAYMOVE, q) != -EAGAIN { return 4; }
        if pattern_gap(q, len, 17).is_some() { 5 } else { 0 }
    })?.finish("the child", &[
        "mlockall or setrlimit failed",
        "growth within RLIMIT_MEMLOCK after mlockall(MCL_FUTURE) was refused",
        "a page gained after mlockall(MCL_FUTURE) is not resident",
        "growth over RLIMIT_MEMLOCK after mlockall(MCL_FUTURE) was not EAGAIN",
        "the mapping lost its data",
    ])
}

pub(super) fn refusals() -> CaseResult {
    let len = 4 * PAGE;
    let room = arena(16)?;
    let p = place(room, 0, 4, PRIVATE, -1)?;
    let target = place(room, 8, 4, PRIVATE, -1)?;
    fill(p, len, 18);
    fill(target, len, 19);
    let odd = at(target, 1);
    let past = usize::MAX & !(PAGE - 1);
    for (what, result, errno) in [
        ("an unknown flag", remap(p, len, len, 8, p), EINVAL),
        ("an unaligned old address", remap(at(p, 1), len, len, MAYMOVE, p), EINVAL),
        ("new_size 0", remap(p, len, 0, MAYMOVE, p), EINVAL),
        ("new_size larger than the address space", remap(p, len, past, MAYMOVE, p), EINVAL),
        ("MREMAP_FIXED without MREMAP_MAYMOVE", remap(p, len, len, FIXED, target), EINVAL),
        ("MREMAP_DONTUNMAP without MREMAP_MAYMOVE", remap(p, len, len, DONTUNMAP, target), EINVAL),
        ("MREMAP_DONTUNMAP with another size", remap(p, len, 2 * len, MAYMOVE | DONTUNMAP, p), EINVAL),
        ("an unaligned new address", remap(p, len, len, MAYMOVE | FIXED, odd), EINVAL),
        ("a new address inside the old range", remap(p, len, len, MAYMOVE | FIXED, at(p, PAGE)), EINVAL),
        ("a new range past the address space", remap(p, len, len, MAYMOVE | FIXED, past as *mut u8), EINVAL),
        ("growth of a range past its mapping", remap(p, 5 * PAGE, 6 * PAGE, MAYMOVE, p), EFAULT),
    ] {
        want_err(what, result, errno)?;
    }
    let hole = free_range(PAGE)? as *mut u8;
    want_err("an address with no mapping", remap(hole, PAGE, 2 * PAGE, MAYMOVE, p), EFAULT)?;
    want_err("the same with MREMAP_FIXED", remap(hole, len, len, MAYMOVE | FIXED, target), EFAULT)?;
    let both = map(0, 2 * PAGE, RW, SHARED, -1)?;
    fill(both, 2 * PAGE, 20);
    for (what, new) in [("a second mapping over the first", PAGE), ("a longer one", 2 * PAGE)] {
        want_err(what, remap(both, 0, new, MAYMOVE | FIXED, both), EINVAL)?;
    }
    want_pattern(both, 2 * PAGE, 20, "the shared mapping after the refusals")?;
    want_pattern(p, len, 18, "the mapping after the refusals")?;
    want_pattern(target, len, 19, "the target after the refusals")
}

pub(super) fn other_processors() -> CaseResult {
    let longest = with_page_workers(false, SEGV_MAPERR, |n| {
        page_rounds(n, |round| {
            let p = anon(PAGE)?;
            fill_byte(p, PAGE, round as u8);
            Ok(p)
        }, |p| {
            let r = remap(p, PAGE, 2 * PAGE, MAYMOVE | FIXED, match arena(2) { Ok(p) => p, Err(_) => return -ENOMEM });
            if is_err(r) { return r; }
            let q = r as u64 as *mut u8;
            i64::from(peek(q) != T_ROUND.load(SeqCst) as u8 || munmap(q, 2 * PAGE) != 0)
        }, "mremap")
    })?;
    value("longest-move", longest / 1000, "us", None);
    let (stale, wrong) = (T_STALE.load(SeqCst), T_WRONG.load(SeqCst));
    check(stale == 0, &format!("{stale} loads that began after mremap returned still read the old address"))?;
    check(wrong == 0, &format!("{wrong} loads read another page's byte"))
}

/// A mapping of the random case: its first page in the arena, and the word
/// that begins each of its pages.
struct Piece { page: usize, words: Vec<u64> }

/// The mappings of the random case, as they should be.
struct Model { base: *mut u8, pieces: Vec<Piece> }

const SPAN: usize = 64;

impl Model {
    fn at(&self, page: usize) -> *mut u8 { at(self.base, page * PAGE) }

    /// Unmap `[from, to)`: cut the pieces there.
    fn cut(&mut self, from: usize, to: usize) {
        let mut left = Vec::new();
        for Piece { page, words } in self.pieces.drain(..) {
            let end = page + words.len();
            if page < from.min(end) { left.push(Piece { page, words: words[..from.min(end) - page].to_vec() }); }
            if to.max(page) < end { left.push(Piece { page: to.max(page), words: words[to.max(page) - page..].to_vec() }); }
        }
        self.pieces = left;
    }

    fn free(&self, from: usize, to: usize) -> bool {
        to <= SPAN && self.pieces.iter().all(|piece| piece.page + piece.words.len() <= from || to <= piece.page)
    }

    /// The first page whose word is not the model's.
    fn wrong(&self) -> Option<usize> {
        self.pieces.iter().find_map(|piece| (0..piece.words.len()).find_map(|k| {
            // SAFETY: the piece is mapped readable, or the case has failed.
            let word = unsafe { core::ptr::read_volatile(self.at(piece.page + k) as *const u64) };
            (word != piece.words[k]).then_some(piece.page + k)
        }))
    }
}

pub(super) fn random() -> CaseResult {
    const STEPS: u64 = 3000;
    catch_faults()?;
    let base = arena(SPAN)?;
    unmap(base, SPAN * PAGE)?;
    let mut model = Model { base, pieces: Vec::new() };
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut below = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 20) as usize % n
    };
    let mut done = [0u64; 3];
    for step in 1..=STEPS {
        let what = |text: &str| format!("step {step}, {text}");
        let choice = below(16);
        if model.pieces.is_empty() || choice == 0 {
            let len = 1 + below(12);
            let page = below(SPAN - len);
            map(model.at(page) as u64, len * PAGE, RW, PRIVATE | MAP_FIXED, -1)?;
            model.cut(page, page + len);
            model.pieces.push(Piece { page, words: vec![0; len] });
            continue;
        }
        let k = below(model.pieces.len());
        let (page, size) = (model.pieces[k].page, model.pieces[k].words.len());
        let from = below(size);
        let len = 1 + below(size - from);
        let (old, end) = (page + from, page + from + len);
        match choice {
            1 => {
                unmap(model.at(old), len * PAGE)?;
                model.cut(old, end);
            }
            2..=5 => for k2 in from..from + len {
                let word = step << 8 | k2 as u64;
                // SAFETY: the page is the piece's, mapped writable.
                unsafe { core::ptr::write_volatile(model.at(page + k2) as *mut u64, word) };
                model.pieces[k].words[k2] = word;
            },
            6 => {
                protect(model.at(old), len * PAGE, PROT_READ)?;
                protect(model.at(old), len * PAGE, RW)?;
            }
            7 if step % 8 == 0 => {
                Child::start(|| {
                    if model.wrong().is_some() { return 1; }
                    for k2 in 0..size {
                        // SAFETY: as above, in the child's own copy.
                        unsafe { core::ptr::write_volatile(model.at(page + k2) as *mut u64, u64::MAX) };
                    }
                    0
                })?.finish("a child", &["a child's pages are not its parent's"])?;
            }
            7..=9 => {
                // Resize without a move.
                let new = 1 + below(16);
                let r = remap(model.at(old), len * PAGE, new * PAGE, 0, base);
                let room = end == page + size && model.free(end, old + new);
                if new <= len || room {
                    check(r == model.at(old) as i64, &what(&format!("{len} to {new} pages returned {}", shown(r))))?;
                    if new <= len { model.cut(old + new, end) } else { model.pieces[k].words.resize(from + new, 0) }
                    done[0] += 1;
                } else {
                    want_err(&what("growth without room"), r, ENOMEM)?;
                }
            }
            _ => {
                // Move, now and then keeping the old mapping.
                let keep = choice == 10;
                let new = if keep { len } else { 1 + below(16) };
                let to = below(SPAN - new);
                let flags = MAYMOVE | FIXED | if keep { DONTUNMAP } else { 0 };
                let r = remap(model.at(old), len * PAGE, new * PAGE, flags, model.at(to));
                if to < end && old < to + new {
                    want_err(&what("a move onto itself"), r, EINVAL)?;
                    continue;
                }
                check(r == model.at(to) as i64, &what(&format!("a move of {len} pages to {new} returned {}", shown(r))))?;
                let mut words = model.pieces[k].words[from..from + len].to_vec();
                words.resize(new, 0);
                if keep { model.pieces[k].words[from..from + len].fill(0) } else { model.cut(old, end) }
                model.cut(to, to + new);
                model.pieces.push(Piece { page: to, words });
                done[1 + usize::from(keep)] += 1;
            }
        }
        if let Some(page) = model.wrong() { return fail(what(&format!("page {page} of the arena has another page's data"))); }
        if step % 16 == 0 {
            for page in (0..SPAN).filter(|&page| model.free(page, page + 1)) {
                load_faults(&what("a load of an address that nothing maps"), model.at(page), SIGSEGV, &[SEGV_MAPERR])?;
            }
        }
    }
    check(done.iter().all(|&count| count > 50), &format!("only {done:?} calls succeeded"))
}
