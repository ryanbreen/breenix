//! The frames behind a run of the caller's pages, for a read(2) that copies
//! file bytes straight into them (docs/plans/seq-read-zero-copy-20261207.md).
//! No kernel types: `user_target` applies these to the address space's
//! VMAs and page tables. Host checks: `tools/regular-read-host-tests`.

/// The user page size.
pub const PAGE: u64 = 4096;

/// The most pages resolved in one pass of the page-table lock.
pub const WINDOW_PAGES: usize = 64;

/// `MmapFlags` bits (`memory::vma`), which are mmap(2)'s.
const MAP_SHARED: u32 = 0x01;
const MAP_PRIVATE: u32 = 0x02;
const MAP_ANONYMOUS: u32 = 0x20;

/// Whether a read may write the frames of a VMA with mmap `flags` straight
/// through the kernel's map: private anonymous memory, with no file behind it
/// (a file's shared pages are its cache pages, and a private file page is the
/// cache's until its first write), no shared-memory object, and no mmap still
/// installing its pages (`Vma::reservation`). Other VMAs' pages go through
/// the fault-handling user copy.
pub fn direct_vma(flags: u32, file_backed: bool, shared_object: bool, installing: bool) -> bool {
    flags & MAP_ANONYMOUS != 0
        && flags & MAP_PRIVATE != 0
        && flags & MAP_SHARED == 0
        && !file_backed
        && !shared_object
        && !installing
}

/// The frames of consecutive user pages from `first`: `count` of them, in
/// order. Each is the physical address of the frame backing that page.
pub struct FrameWindow {
    first: u64,
    count: usize,
    frames: [u64; WINDOW_PAGES],
}

impl FrameWindow {
    pub const fn new() -> Self {
        Self { first: 0, count: 0, frames: [0; WINDOW_PAGES] }
    }

    /// Forget the frames.
    pub fn clear(&mut self) {
        self.count = 0;
    }

    /// The frame of the page at `page` (page-aligned), if the window holds it.
    pub fn frame(&self, page: u64) -> Option<u64> {
        let index = page.checked_sub(self.first)? / PAGE;
        (index < self.count as u64).then(|| self.frames[index as usize])
    }

    /// Replace the window with the frames of the pages from `page`
    /// (page-aligned) below `end`, at most `WINDOW_PAGES`, stopping at the
    /// first page `resolve` gives no frame for.
    pub fn fill(&mut self, page: u64, end: u64, mut resolve: impl FnMut(u64) -> Option<u64>) {
        self.first = page;
        self.count = 0;
        let mut at = page;
        while at < end && self.count < WINDOW_PAGES {
            let Some(frame) = resolve(at) else { break };
            self.frames[self.count] = frame;
            self.count += 1;
            at += PAGE;
        }
    }
}

/// The user pages, page-aligned, holding the first and last of `count > 0`
/// bytes at `address`.
pub fn bounding_pages(address: u64, count: usize) -> (u64, u64) {
    let last = address + (count as u64 - 1);
    (address & !(PAGE - 1), last & !(PAGE - 1))
}
