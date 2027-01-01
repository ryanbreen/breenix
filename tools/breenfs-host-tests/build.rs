// Compile the mapping entry points against pinned host pages, without a guest
// frame allocator or page tables. The traversal/copy/barrier code is production.
use std::{env, fs, path::PathBuf};

fn item(source: &str, marker: &str) -> String {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing {marker}"));
    let brace = start + source[start..].find('{').unwrap();
    let mut depth = 0;
    for (offset, byte) in source.bytes().enumerate().skip(brace) {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return source[start..=offset].to_owned();
                }
            }
            _ => {}
        }
    }
    panic!("unclosed {marker}");
}
fn main() {
    // Test tiers (ruling DEV-300(2)): BREENIX_PREMERGE=1 builds the pre-merge
    // tier, cfg(premerge), into the crates that run this script
    // (breenfs-host-tests, vfs-host-tests and breenfs-sim).
    println!("cargo::rustc-check-cfg=cfg(premerge)");
    println!("cargo:rerun-if-env-changed=BREENIX_PREMERGE");
    if env::var("BREENIX_PREMERGE").as_deref() == Ok("1") {
        println!("cargo::rustc-cfg=premerge");
    }
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("../..");
    let path = root.join("kernel/src/memory/file_map.rs");
    println!("cargo:rerun-if-changed={}", path.display());
    let mut source = fs::read_to_string(path).unwrap();
    // file_map.rs's child module file_map_retire.rs holds two MapState methods;
    // here they join the other methods in one impl, where `refresh` is private.
    let retire = root.join("kernel/src/memory/file_map_retire.rs");
    println!("cargo:rerun-if-changed={}", retire.display());
    source.push_str(&fs::read_to_string(retire).unwrap().replace("    pub(super) fn refresh(", "    fn refresh("));
    let mut out = String::new();
    for marker in [
        "fn pages(",
        "struct WritebackPage",
        "struct PageVec<T>",
        "impl<T> PageVec<T>",
        // The FileCache's pages (E3-6): the radix tree, the descriptor flags,
        // the LRU links and the reclaim scan. Only the descriptor table, the
        // frames and the LRU locks are host stand-ins.
        "unsafe impl NodeSource for CacheNodes",
        "impl PageLinks for DescLinks",
        "fn lru_insert(",
        "fn lru_remove(",
        "fn mark_referenced(",
        "#[derive(Clone, Copy, Debug)]\nstruct PageRef",
        // Dirty as a page flag (E3-8): a generation's frame references and
        // the write through the cache.
        "pub struct GenFrame",
        "impl GenFrame",
        "pub(crate) struct CacheWrite",
        "struct WritePage",
        "impl CacheWrite",
        "impl Drop for CacheWrite",
        "impl PageRef",
        "struct PageMap",
        "unsafe impl Send for PageMap",
        "impl core::fmt::Debug for PageMap",
        "struct PageIter<'a>",
        "impl Iterator for PageIter<'_>",
        "impl PageMap",
        "impl Drop for PageMap",
        "#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]\npub(crate) struct ReclaimReport",
        "struct Isolated",
        "enum Verdict",
        "impl Isolated",
        "pub(crate) fn reclaim(",
        "pub(crate) fn reclaim_zones(",
        "pub(crate) fn page_daemon_pass(",
        "pub(crate) fn page_daemon_pass_in(",
        "fn hold_isolated(",
        "fn settle_isolated(",
        "pub(crate) fn walk_for_allocation(",
        "fn walk_zone(",
        "pub(crate) struct PageDaemon",
        "impl PageDaemon",
        "pub(crate) fn cache_counts(",
        "impl MapShared",
        "fn bound_runs(",
        "fn held_runs(",
        // Population is production code; MappingIo is the host BreenFS transfer.
        "struct Claim",
        "#[derive(Debug, Default)]\nstruct WindowOutcome",
        "impl WindowOutcome",
        "pub(crate) enum MapError",
        "impl MapError",
        "impl From<Errno> for MapError",
        "pub(crate) struct PageClaim",
        "impl Drop for PageClaim",
        "pub(crate) struct Population",
        "impl core::ops::Deref for Population",
        "pub(crate) fn populate(",
        "pub(crate) fn populate_stream(",
        // Lazy mappings (E3-11): mmap's population, a fault's fill of an
        // absent page and its cluster, and fault-around's window and installs.
        "pub(crate) fn mmap_populates(",
        "pub(crate) fn populate_for_mmap(",
        "pub(crate) fn fault_cluster(",
        "pub(crate) fn fill_for_fault(",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]\npub(crate) enum FaultOutcome",
        "pub(crate) struct FaultFill",
        "impl FaultFill",
        // What a store into a shared page waits for, and a mount that has stopped.
        "enum Stores",
        "#[derive(Clone, Copy, PartialEq, Eq)]\nenum Entries",
        "struct Blank",
        "impl Drop for Blank",
        "pub(crate) trait AroundTable",
        "pub(crate) fn neighbor_window(",
        "fn map_around<",
        "fn read_ahead(",
        "pub(crate) fn populate_through(",
        "enum Transfer<'a>",
        "impl Transfer<'_>",
        // The read through the cache (E3-7) is production.
        "pub(crate) fn read_cached(",
        "pub(crate) fn read_cached_into<",
        "fn copy_cached<",
        "fn read_ahead_from(",
        "fn claim_pages(",
        "#[derive(Clone, Copy, PartialEq, Eq)]\nenum Others",
        "fn fill_claimed(",
        "fn merge_batch(",
        "fn note_window_failure(",
        "fn await_windows(",
        // The readahead worker's queue, its budget and its passes (E3-5).
        "pub(crate) struct ReadaheadJob",
        "pub(crate) struct ReadaheadQueue",
        "pub(crate) struct ResidentWindow",
        "impl ReadaheadQueue",
        "pub(crate) fn readahead_max(",
        "pub(crate) fn readahead_cost(",
        "fn readahead_limit(",
        "pub(crate) fn readahead_charged(",
        "pub(crate) fn readahead_resident(",
        "enum Queued",
        "fn queue_window(",
        "pub(crate) fn advise_willneed(",
        "pub(crate) fn advise_dontneed(",
        "pub(crate) fn readahead_pass(",
        "fn resident_cost(",
        "pub(crate) fn forget_windows(",
        "fn retire_window(",
        "pub(crate) fn readahead_counts(",
        // The fill interface (E3-4): batches of claimed frames, their
        // outcomes, the default fill through a transfer, and the host window.
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]\npub enum FillPage",
        "pub struct FrameVec",
        "struct FrameSegment",
        "impl FrameVec",
        "pub struct FillBatch",
        "impl FillBatch",
        "pub fn fill_by_reads(",
        "pub mod fill_window",
        "pub(crate) fn fill_counts(",
        "pub(crate) fn read_hits(",
        // Exec admission and the running-image write rule (E3-3) are production.
        "impl Drop for WriteOpen",
        "impl Drop for DiskFile",
        "impl Drop for ExecLoad",
        "pub(crate) struct ExecImage",
        "impl<'a> ExecImage<'a>",
        "pub(crate) fn exec_copy_fallbacks(",
        "pub(crate) fn note_exec_fallback(",
        "pub(crate) fn etxtbsy_refusals(",
        // Exec's cached PT_LOAD: its exec binding and the entries it installs
        // (E3-3); the page table, VMA and `bind` record are host stand-ins.
        "impl ExecImage<'_>",
    ] {
        out.push_str(&item(&source, marker));
        out.push('\n');
    }
    // The entry flags exec and the fault path install, over host flag bits.
    out.push_str(&item(&source, "fn entry_flags(")
        .replace("crate::syscall::memory_common::prot_to_page_flags", "prot_to_page_flags"));
    out.push('\n');
    let common = root.join("kernel/src/syscall/memory_common.rs");
    println!("cargo:rerun-if-changed={}", common.display());
    out.push_str(&item(&fs::read_to_string(common).unwrap(), "pub fn prot_to_page_flags("));
    out.push('\n');
    // Binding lifetime is production code; only the host owner's type/name differ.
    out.push_str(&item(&source, "impl Drop for Binding")
        .replace("impl Drop for Binding", "impl Drop for HostBindingOwner")
        .replace("self.handle", "self.node"));
    out.push('\n');
    // The refusal error that bind and mprotect report as EBUSY (DEV-44).
    for marker in ["pub(crate) const ROOT_FROZEN", "pub(crate) const STOPPED"] {
        let start = source.find(marker).unwrap_or_else(|| panic!("missing {marker}"));
        let end = start + source[start..].find(";\n").unwrap();
        out.push_str(&source[start..=end]);
        out.push('\n');
    }
    // The fault's page choice and its absent-page count (E3-2) are production.
    // The running-image refusal (E3-3) mmap reports as ETXTBSY is production too.
    for marker in ["static WRITING", "static ABSENT_BOUND", "static EXEC_COPY_FALLBACKS", "static ETXTBSY_REFUSALS",
        "static READ_HITS", "static FILLS", "static FILL_PAGES", "static FILL_ERRORS", "static FILL_DISCARDED",
        "static READAHEAD_ISSUED", "static READAHEAD_FILLED", "static READAHEAD_DROPPED",
        "static READAHEAD_WAITS", "static NEXT_CLAIM",
        "const PAGE_DIRTY", "const PAGE_CODE_SYNCED", "const PAGE_NEXT_WINDOW", "const PAGE_STAGED:",
        "const PAGE_STAGED_GEN", "const PAGE_IN_GENERATION:", "const PAGE_RESERVED", "static RESIDENT_PAGES", "static RECLAIM_SCANNED",
        "static RECLAIM_ISOLATED", "static RECLAIM_FREED", "static RECLAIM_BUSY",
        "struct CacheNodes;", "struct DescLinks;", "const SPARE_NODES", "const PAGE_ENTRY_BYTES",
        "pub(crate) const PAGES_PER_HOLD",
        "const KEPT_ABOVE",
        "pub(crate) const CLUSTER_PAGES",
        "pub(crate) const AROUND_PAGES",
        "pub(crate) struct WriteOpen(", "pub(crate) struct DiskFile(", "static DISK_FILES", "struct ExecLoad(", "pub(crate) const TEXT_BUSY"] {
        let start = source.find(marker).unwrap_or_else(|| panic!("missing {marker}"));
        let end = start + source[start..].find(";\n").unwrap();
        out.push_str(&source[start..=end]);
        out.push('\n');
    }
    out.push_str(&item(&source, "pub struct RemovedFrom"));
    out.push_str(&item(&source, "impl RemovedFrom {"));
    out.push_str(&item(&source, "pub(crate) fn absent_bound("));
    out.push('\n');
    out.push_str("impl MapInner {\n");
    for marker in ["    fn bound(", "    fn kept(", "    fn deny_write(", "    fn writers(", "    fn refuse_text_busy(", "    fn make_executable(", "    fn gain_writable_shared(", "    fn mark_populating(", "    fn unbacked(", "    fn new_holes(", "    fn reserve_holes(", "    fn add_holes(", "    fn drop_unbound_holes(", "    fn drop_stale_view(","    fn drop_holes(", "    fn reserve_poison(", "    fn poison(", "    fn absent(", "    fn fault_frame(", "    fn fill_hole(", "    fn stores(", "    fn note_stores(", "    fn store_unwaited("] {
        out.push_str(&item(&source, marker));
        out.push('\n');
    }
    out.push_str("}\n");
    for marker in [
        "pub(crate) fn writeback_buffer(",
        "pub(crate) fn sync_range(",
        "pub(crate) fn stage_range_with_buffer(",
        "fn write_range_with_buffer(",
        "pub(crate) struct SyncMaps",
        "impl<'a, T: core::ops::Deref<Target = VNode>> SyncMaps",
        "impl<T: core::ops::Deref<Target = VNode>> Drop for SyncMaps",
    ] {
        out.push_str(&item(&source, marker));
        out.push('\n');
    }
    out.push_str("impl MapState {\n");
    for marker in [
        "    fn refresh(",
        // The I/O lock (E3-7, docs/plans/e3-page-cache.md 7.3).
        "    fn io_shared(",
        "    pub(crate) fn io_exclusive(",
        "    pub(crate) fn io_parks(",
        "    fn drop_unheld_holes(",
        "    pub(crate) fn overlay(",
        "    pub(crate) fn resync_unbound(",
        "    pub(crate) fn prepare_write(",
        "    pub(crate) fn prepare_cache_write(",
        "    pub(crate) fn disown(",
        "    pub(crate) fn adopt_generation<",
        "    pub(crate) fn cached_frame(",
        "    pub(crate) fn note_change(",
        "    pub(crate) fn last_change(",
        "    pub(crate) fn keeps_above(",
        "    pub(crate) fn set_removed(",
        "    pub(crate) fn removed(",
        "    pub(crate) fn wb_err_seq(",
        "    pub(crate) fn note_wb_err(",
        "    pub(crate) fn page_generation(",
        "    pub(crate) fn cached_page(",
        "    pub(crate) fn mark_populations(",
        "    pub(crate) fn commit_write(",
        "    pub(crate) fn commit_punch(",
        "    pub(crate) fn prepare_resize(",
        "    pub(crate) fn invalidate(",
        "    pub(crate) fn transition(",
        "    pub(crate) fn growth_to_wait_for(&self, published",
        "    pub(crate) fn sized(",
        "    fn unreserve(",
        "    pub(crate) fn revoke_shared_stores(",
        "    pub(crate) fn note_reserved(",
        "    pub(crate) fn repair(",
        "    pub(crate) fn abandon_population(",
        "    pub(crate) fn writable_shared(",
        "    pub(crate) fn open_writer(",
        "    pub(crate) fn back_disk(",
        "    pub(crate) fn disks(",
        "    pub(crate) fn backs_disk(",
        "    pub(crate) fn refuse_text_busy(",
        "    pub(crate) fn has_dirty(",
        "    pub(crate) fn dirty_indexes(",
        "    pub(crate) fn counts(",
        "    pub(crate) fn unstaged(",
        "    pub(crate) fn nonempty(",
        "    pub(crate) fn needs_service(",
        "    pub(crate) fn idle(",
        "    pub(crate) fn unbound(",
        "    pub(crate) fn holders(",
        "    pub(crate) fn drop_unbound_clean(",
        "    pub(crate) fn cache_pages(",
        "    fn retains(",
        "    pub(crate) fn adopt_filesystem(",
        "    pub(crate) fn request_writeback(",
        "    fn requeue_writeback(",
        "    pub(crate) fn writeback_pending(",
        "    pub(crate) fn writeback(",
        "    fn writeback_snapshot(",
        "    pub(crate) fn refresh_writeback(",
        "    pub(crate) fn complete_writeback(",
        "    pub(crate) fn complete_writeback_through(",
        "    pub(crate) fn service_writeback(",
        "    pub(crate) fn eviction_pending(",
        "    pub(crate) fn discard_unobserved(",
        "    pub(crate) fn evict(",
    ] {
        out.push_str(&item(&source, marker));
        out.push('\n');
    }
    // Transactional service barriers may supply their own generation publisher.
    let marker = "    pub(crate) fn service_writeback_with(";
    if source.contains(marker) {
        out.push_str(&item(&source, marker));
    }
    out.push_str("}\n");
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("mapping_entries.rs"),
        out.replace("pub(crate)", "pub"),
    )
    .unwrap();
}
