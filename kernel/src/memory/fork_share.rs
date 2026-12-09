//! Which of a forking parent's user pages the child's table gets an entry
//! for (fork-exec 4). Core-only: `process::fork::setup_cow_pages_with_vmas`
//! asks `leave_for_fault` for each leaf, and
//! `tools/pagetable-host-tests` checks the same decision.
//!
//! A page of a private file mapping without PROT_WRITE, whose entry maps
//! the file cache's own page for that offset, holds the file's bytes for
//! that offset: the child's first access to it faults and maps the same
//! cache page (`file_map::resolve_file_page`). Leaving that entry out of the
//! child's table saves the fork its share of the page (a child-table walk,
//! a leaf custody record and a frame reference) and saves the child's exec
//! or exit the same leaf's retirement. A fork-exec child touches a few of
//! the parent's text pages before its exec, and a parent's text is most of
//! its resident pages.
//!
//! The child's table keeps the entry of a private copy (whose frame metadata
//! names no file cache), a page of a writable or shared mapping, anonymous
//! memory, and a page of a mapping whose binding holds parked private
//! copies.

/// A file binding as the fork sees it: the file cache's owner word (the
/// value the frame metadata records for its pages), and the binding's
/// first address and the file page index there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileView {
    pub owner: u64,
    pub va: u64,
    pub pgoff: u64,
}

/// The VMA a leaf lies in: MAP_SHARED, PROT_WRITE, and its file binding
/// when it is a private file mapping with no parked private copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LeafVma {
    pub shared: bool,
    pub writable: bool,
    pub file: Option<FileView>,
}

/// Whether the child is left to fault the page at `address` in, rather than
/// given its entry. `entry_writable` is the parent's descriptor's write
/// permission; `frame_cache` is the owner word and page index the frame
/// metadata records for the entry's frame ((0, 0) for a frame in no cache).
pub(crate) fn leave_for_fault(
    vma: Option<&LeafVma>,
    address: u64,
    entry_writable: bool,
    frame_cache: (u64, u64),
) -> bool {
    let Some(vma) = vma else { return false };
    let Some(file) = vma.file else { return false };
    if vma.shared || vma.writable || entry_writable || address < file.va {
        return false;
    }
    let index = file.pgoff + (address - file.va) / 4096;
    file.owner != 0 && frame_cache == (file.owner, index)
}
