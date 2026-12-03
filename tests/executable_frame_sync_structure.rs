//! K5 PR 1 (anonymous fault-ahead), review round 2's Critical: on ARM64, a
//! frame the kernel zeroed or copied must have its data cleaned to the point
//! of unification and the instruction caches invalidated before a user
//! mapping may fetch instructions from it (Arm ARM, instruction cache
//! coherency); a recycled frame's old instructions can otherwise still be
//! fetched. Fault-ahead maps zeroed pages a process has not touched, under a
//! protection without execute, and mprotect can later add execute.
//!
//! These eight paths give a user mapping execute permission over a frame the
//! kernel filled, and each must go through `anon_map::sync_for_execution`
//! before the entry that allows the fetch is written:
//! - mprotect, for each resident page that gains execute;
//! - an eager anonymous mmap with PROT_EXEC;
//! - an eager anonymous mmap's later pages, when mprotect added execute
//!   to them while it was mapping (review round 3);
//! - brk, whose heap is mapped without NO_EXECUTE;
//! - mlock/MAP_POPULATE population of an executable anonymous VMA;
//! - a shared-memory first touch through an executable mapping;
//! - the zero-fill of a fault in an executable private anonymous VMA;
//! - the copy a store to an absent page of an executable private writable
//!   file mapping maps at once (phase 3 gap plan section 19).
//!
//! The cache maintenance runs only on ARM64 hardware, so no host test can
//! observe it; this reads the production source, as the other
//! `*_structure` tests do.
//!
//! Run: scripts/run-structure-tests.sh executable_frame_sync_structure

use std::fs;
use std::path::PathBuf;

const SYNC: &str = "sync_for_execution(";

fn source(rel: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

/// The text of `fn name`, generic or not, up to the next top-level item or
/// the file's end.
fn function<'a>(text: &'a str, name: &str) -> &'a str {
    let start = text
        .find(&format!("fn {name}("))
        .or_else(|| text.find(&format!("fn {name}<")))
        .unwrap_or_else(|| panic!("fn {name} not found"));
    let rest = &text[start..];
    let end = rest[1..].find("\n}\n").map_or(rest.len(), |at| at + 3);
    &rest[..end]
}

/// The text of the impl block that starts with `header`.
fn impl_block<'a>(text: &'a str, header: &str) -> &'a str {
    let start = text.find(header).unwrap_or_else(|| panic!("{header} not found"));
    let rest = &text[start..];
    let end = rest.find("\n}\n").map_or(rest.len(), |at| at + 3);
    &rest[..end]
}

/// `body` calls the sync before the first `install`, which must be present.
fn sync_before(body: &str, install: &str, site: &str) {
    let installed = body.find(install).unwrap_or_else(|| panic!("{site}: `{install}` not found"));
    let synced = body.find(SYNC).unwrap_or_else(|| panic!("{site}: no {SYNC}) before `{install}`"));
    assert!(synced < installed, "{site}: {SYNC}) comes after `{install}`");
}

#[test]
fn mprotect_syncs_pages_that_gain_execute_before_any_entry_changes() {
    let mmap = source("kernel/src/syscall/mmap.rs");
    let body = function(&mmap, "sys_mprotect");
    sync_before(body, "protect_commit(", "sys_mprotect (file VMAs)");
    sync_before(body, "update_page_flags(", "sys_mprotect (anonymous VMAs)");
    sync_before(body, "shmem::protect_page(", "sys_mprotect (shared memory)");
}

#[test]
fn an_eager_executable_mmap_syncs_its_frames_before_mapping_them() {
    let mmap = source("kernel/src/syscall/mmap.rs");
    let body = function(&mmap, "sys_mmap");
    let zeroed = body.find("allocate_zeroed_frames(").expect("sys_mmap's eager frames");
    sync_before(&body[zeroed..], "map_prepared_frames(", "sys_mmap (eager anonymous)");
}

/// Review round 3, Critical (a): sys_mmap syncs its eager frames only when
/// the mapping is asked for with PROT_EXEC, but mprotect can add execute to
/// part of the range between two of `map_prepared_frames`' lock sections,
/// and it syncs only the pages already mapped. Each later page is mapped
/// with its VMA's new protection, so `map_prepared_frames` syncs a frame
/// whose flags allow execute when the caller's flags did not.
#[test]
fn an_eager_mmap_syncs_a_frame_that_mprotect_made_executable_before_mapping_it() {
    let common = source("kernel/src/syscall/memory_common.rs");
    let body = function(&common, "map_prepared_frames");
    let owner = body.find("owner.prot").expect("map_prepared_frames reads its VMA's protection");
    sync_before(&body[owner..], ".map_page(", "map_prepared_frames (protection changed meanwhile)");
}

#[test]
fn brk_syncs_its_executable_heap_frames_before_mapping_them() {
    let memory = source("kernel/src/syscall/memory.rs");
    sync_before(function(&memory, "sys_brk"), ".map_page(", "sys_brk");
}

#[test]
fn population_syncs_an_executable_anonymous_frame_before_mapping_it() {
    let advice = source("kernel/src/syscall/memory_advice.rs");
    sync_before(function(&advice, "populate_page"), ".map_page(", "memory_advice::populate_page");
}

#[test]
fn a_shared_memory_first_touch_syncs_an_executable_page_before_mapping_it() {
    let fault = source("kernel/src/ipc/shmem/fault.rs");
    sync_before(function(&fault, "resolve_page"), ".map_page(", "shmem::fault::resolve_page");
}

#[test]
fn an_executable_zero_fill_syncs_its_frame() {
    let anon = source("kernel/src/memory/anon_map.rs");
    let zero_fill = impl_block(&anon, "impl super::fault_ahead::ZeroFill for Anon<'_>");
    assert!(function(zero_fill, "zeroed_frame").contains(SYNC), "Anon::zeroed_frame does not call {SYNC})");
}

/// A store to an absent page of a private writable file mapping maps a copy
/// of the cache page at once (phase 3 gap plan section 19); in an
/// executable mapping the copy is synced before the entry is written.
/// `map_absent` takes the copy (`copy_resident`) before it installs it.
#[test]
fn a_private_file_store_syncs_its_copy_before_mapping_it() {
    let file_map = source("kernel/src/memory/file_map.rs");
    let table = impl_block(&file_map, "impl super::private_store::AbsentTable for ");
    assert!(function(table, "copy_resident").contains(SYNC), "file_map's copy_resident does not call {SYNC})");
    assert!(!function(table, "install_copy").contains("copy_nonoverlapping"), "install_copy copies after the sync");
    let store = source("kernel/src/memory/private_store.rs");
    let map = function(&store, "map_absent");
    let copied = map.find("copy_resident()").expect("map_absent takes a copy");
    let installed = map.find("install_copy(").expect("map_absent installs the copy");
    assert!(copied < installed, "map_absent installs the copy before taking it");
}

/// The shared helper cleans each frame's data lines to the point of
/// unification before it invalidates the instruction caches, on ARM64.
#[test]
fn the_sync_cleans_each_frame_then_invalidates_the_instruction_caches() {
    let anon = source("kernel/src/memory/anon_map.rs");
    let body = function(&anon, "sync_for_execution");
    let arm = body.find("target_arch = \"aarch64\"").expect("sync_for_execution has an ARM64 body");
    let clean = body[arm..].find("clean_page_to_pou(").expect("sync_for_execution cleans each frame");
    let invalidate = body[arm..].find("invalidate_icache_all(").expect("sync_for_execution invalidates the I-caches");
    assert!(clean < invalidate, "the I-caches are invalidated before the frames are cleaned");
}
