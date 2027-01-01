//! E1-12: a memory syscall that refuses with ENOMEM (or another errno) leaves
//! the address space as it was: no VMA, page-table, lock or frame change is
//! published before the last step that can fail (E1 plan, E1-12 row).
//!
//! These are structural checks of the kernel source, which the host cannot
//! run: each names the order of steps a function must keep, read from the
//! function's own code with comments removed.
use std::path::{Path, PathBuf};

use syn::spanned::Spanned;
use syn::visit::Visit;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// One function of a source file: its name, the `cfg` attributes on it, and
/// its code with comments and whitespace removed.
struct Function {
    name: String,
    cfg: String,
    code: String,
}

struct Collect<'a> {
    lines: &'a [&'a str],
    out: Vec<Function>,
}

impl Collect<'_> {
    fn add(&mut self, name: String, attrs: &[syn::Attribute], span: proc_macro2::Span) {
        let cfg = attrs
            .iter()
            .filter(|attr| attr.path().is_ident("cfg"))
            .map(|attr| {
                let (start, end) = (attr.span().start(), attr.span().end());
                self.lines[start.line - 1..end.line].concat()
            })
            .collect::<String>()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let (start, end) = (span.start().line, span.end().line);
        let code = self.lines[start - 1..end]
            .iter()
            .map(|line| line.split("//").next().unwrap_or(""))
            .collect::<String>()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        self.out.push(Function { name, cfg, code });
    }
}

impl<'ast> Visit<'ast> for Collect<'_> {
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.add(item.sig.ident.to_string(), &item.attrs, item.span());
        syn::visit::visit_item_fn(self, item);
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.add(item.sig.ident.to_string(), &item.attrs, item.span());
        syn::visit::visit_impl_item_fn(self, item);
    }
}

/// The code of the functions named `name` in `file` whose `cfg` mentions
/// `cfg` (any function when `cfg` is empty).
fn code(file: &str, name: &str, cfg: &str) -> Vec<String> {
    let source = std::fs::read_to_string(repo().join(file)).unwrap();
    let lines: Vec<&str> = source.lines().collect();
    let syntax = syn::parse_file(&source).unwrap();
    let mut collect = Collect { lines: &lines, out: Vec::new() };
    collect.visit_file(&syntax);
    let found: Vec<String> = collect
        .out
        .into_iter()
        .filter(|f| f.name == name && f.cfg.contains(cfg))
        .map(|f| f.code)
        .collect();
    assert!(!found.is_empty(), "{file}: no function {name} ({cfg})");
    found
}

/// The one function named `name` in `file`.
fn only(file: &str, name: &str) -> String {
    let mut found = code(file, name, "");
    assert_eq!(found.len(), 1, "{file}: {} functions named {name}", found.len());
    found.pop().unwrap()
}

/// The offset of the first `needle` in `code`.
fn at(code: &str, needle: &str, what: &str) -> usize {
    code.find(needle).unwrap_or_else(|| panic!("{what}: no `{needle}`"))
}

/// `first` occurs, and before any `second`.
fn before(code: &str, first: &str, second: &str, what: &str) {
    let a = at(code, first, what);
    let b = at(code, second, what);
    assert!(a < b, "{what}: `{first}` must come before `{second}`");
}

/// x86 `ProcessPageTable::new` reserves the PDPT's custody record and finds
/// the master root before it takes the root frame, and gives the root back
/// if the PDPT frame is refused: a `FrameLease` is a plain token, so a lease
/// dropped on an error return is a frame claimed for ever.
#[test]
fn x86_root_frame_is_returned_on_every_refusal() {
    let new = code("kernel/src/memory/process_memory.rs", "new", "target_arch=\"x86_64\"")
        .into_iter()
        .find(|code| code.contains("inherit_master_slots"))
        .expect("x86 ProcessPageTable::new");
    let what = "x86 ProcessPageTable::new";
    before(&new, "tables.reserve()", "letroot_lease=", what);
    before(&new, "master_kernel_pml4()", "letroot_lease=", what);
    at(&new, "return_lease(root_lease)", what);
}

/// Under mlockall(MCL_FUTURE) mmap refuses a mapping past RLIMIT_MEMLOCK with
/// EAGAIN (mmap(2)), but a heap refusal of the lock record is ENOMEM, so
/// neither placement nor the publication check turns a heap refusal of the
/// lock preparation into EAGAIN. A failed mapping that removes its VMAs also
/// removes their locks whenever one more interval fits, rather than only when
/// the heap grants two more.
#[test]
fn mmap_lock_refusals_keep_their_errno_and_rollback_drops_the_lock() {
    for (file, name) in [
        ("kernel/src/syscall/mmap.rs", "sys_mmap"),
        ("kernel/src/syscall/mmap.rs", "clear_for_mapping"),
    ] {
        let code = only(file, name);
        let what = format!("{file} {name}");
        assert!(!code.contains("prepare_future("), "{what}: every lock refusal becomes EAGAIN");
        at(&code, "prepare_future_mapping(", &what);
    }
    let rollback = only("kernel/src/syscall/memory_common.rs", "unmap_reservation");
    let what = "unmap_reservation";
    assert!(!rollback.contains("reserve_split()"), "{what}: removal waits on two more intervals");
    at(&rollback, "try_remove(", what);
}

/// munmap of a range whose ends fall inside two different file VMAs splits
/// the first, then the second. The second split can be refused, so
/// unmap_range joins the first split back before it returns the error, and
/// the address space keeps the VMAs and reverse-map bindings it had.
#[test]
fn munmap_rejoins_its_first_file_split_when_the_second_is_refused() {
    let code = only("kernel/src/syscall/mmap.rs", "unmap_range");
    let what = "unmap_range";
    let first = at(&code, "file_map::isolate(", what);
    let second = first + 1 + at(&code[first + 1..], "file_map::isolate(", what);
    let rejoin = at(&code, "file_map::rejoin(", what);
    assert!(rejoin > second, "{what}: the rejoin must follow the second split");
    at(&only("kernel/src/memory/file_map.rs", "rejoin"), "bindings", "file_map::rejoin");
}

/// A truncation revokes a file's bindings by increasing id and drops the locks
/// between them. A join gives the pages of the second to the first, whose id it
/// may have passed, so the joined binding goes to the end under a new id.
#[test]
fn a_joined_file_mapping_is_still_ahead_of_a_revocation() {
    let what = "file_map::rejoin";
    let rejoin = only("kernel/src/memory/file_map.rs", "rejoin");
    before(&rejoin, "head.id=next_binding()", "inner.bindings.push(head)", what);
    before(&rejoin, "inner.bindings.push(head)", "binding.id=joined", what);
    let revoke = only("kernel/src/memory/file_map.rs", "revoke");
    at(&revoke, "partition_point(|rec|rec.id<id)", "MapState::revoke");
}

/// The mapper links each missing table into its parent before it asks for
/// the next one, so a refusal partway leaves tables linked that no mapping
/// asked for. map_page_as makes the tables a user page needs before the
/// mapper runs, from frames taken first; brk makes the tables for its whole
/// growth before it maps the first page; and a failed eager mmap gives back
/// the tables its removed VMAs no longer need.
#[test]
fn mappings_make_their_tables_before_publishing_any() {
    let map_page = only("kernel/src/memory/process_memory.rs", "map_page_as");
    before(&map_page, "prepare_user_range(", "map_to_with_table_flags(", "map_page_as");
    let brk = only("kernel/src/syscall/memory.rs", "sys_brk");
    before(&brk, "prepare_user_range(", ".map_page(", "sys_brk");
    let rollback = only("kernel/src/syscall/memory_common.rs", "unmap_reservation");
    at(&rollback, "reclaim_empty_tables(", "unmap_reservation");
}

/// MAP_FIXED removes the mapping it replaces in clear_for_mapping. The steps
/// that can be refused come before that, so a refused MAP_FIXED leaves the
/// old mapping and its data:
/// - the eager anonymous path makes its page tables and leaf records first,
///   and the clear keeps the tables it empties for the new mapping;
/// - the file path registers its binding, covering no page yet, first, and
///   only widens it after the clear;
/// - a MAP_LOCKED shared-memory mapping charges and reserves its lock first,
///   instead of calling mlock after publication and munmap on refusal.
#[test]
fn map_fixed_refusals_come_before_the_old_mapping_is_removed() {
    let mc = "kernel/src/syscall/memory_common.rs";
    let eager = only(mc, "map_prepared_frames");
    before(&eager, "prepare_user_range(", "clear_for_mapping(", "map_prepared_frames");
    at(&eager, "EmptyTables::Keep", "map_prepared_frames");

    let file = only("kernel/src/syscall/mmap.rs", "map_file");
    before(&file, "file_map::bind_pending(", "clear_for_mapping(", "map_file");
    before(&file, "clear_for_mapping(", ".cover(", "map_file");
    assert!(!file.contains("file_map::bind("), "map_file: a refusable bind after the clear");

    let shm = only("kernel/src/ipc/shmem.rs", "map_range_with_reader");
    let what = "shmem map_range_with_reader";
    assert!(!shm.contains("sys_munmap("), "{what}: a refusal after publication unmaps");
    assert!(!shm.contains("sys_mlock("), "{what}: MAP_LOCKED is refused after publication");
    before(&shm, "clear_for_mapping(", "push_vma(", what);
    // Its refusals are those of every mapping, the limit of what is locked among them.
    let clear = only("kernel/src/syscall/mmap.rs", "clear_for_mapping");
    before(&clear, "prepare_future_mapping(", "unmap_range(", "clear_for_mapping");
}

/// MADV_DONTNEED discards pages in batches. A hole, a locked page or a
/// refused private copy found in a later batch returned an error after the
/// earlier batches were already discarded or zeroed. The whole range is
/// checked, and its shared copy-on-write pages copied, in a pass that
/// changes no contents, before the first page is discarded.
#[test]
fn madvise_dontneed_checks_the_whole_range_before_discarding() {
    let code = only("kernel/src/syscall/memory_advice.rs", "sys_madvise");
    before(
        &code,
        "dontneed_pass(start,end,Pass::Check)?;",
        "dontneed_pass(start,end,Pass::Discard)",
        "sys_madvise",
    );
}

/// mprotect over several VMAs changed each in turn, so a later VMA's refused
/// private copy or file split returned ENOMEM after earlier pages and VMAs
/// had their new protection. The VMAs' refusable steps (the anonymous
/// pages' copy-on-write copies, each file part's references, authority and
/// split) are made first, and a refusal undoes the file parts already
/// prepared, before any protection changes.
#[test]
fn mprotect_prepares_every_vma_before_changing_one() {
    let code = only("kernel/src/syscall/mmap.rs", "sys_mprotect");
    let what = "sys_mprotect";
    assert!(!code.contains("file_map::protect("), "{what}: a file VMA changes before the next is prepared");
    before(&code, "file_map::protect_prepare(", "file_map::protect_commit(", what);
    before(&code, ".abandon(", "file_map::protect_commit(", what);
    before(&code, "resolve_cow_write(", "file_map::protect_commit(", what);
}

/// A shared writable mapping clears its file's set-ID bits (and changes its
/// ctime) before the mapping is published, outside PROCESS_MANAGER. The
/// refusals that need no PROCESS_MANAGER come before that clear: mmap's
/// population and its room for the VMA and the binding, and mprotect's
/// coverage, access and RLIMIT_DATA checks and its room for the VMA splits
/// and file parts.
#[test]
fn set_id_bits_are_cleared_after_the_refusals_that_can_come_first() {
    let mm = "kernel/src/syscall/mmap.rs";
    let file = only(mm, "map_file");
    before(&file, "file_map::populate_for_mmap(", "drop_writer_privilege(", "map_file");
    before(&file, "reserve_binding(", "drop_writer_privilege(", "map_file");
    at(&only(mm, "sys_mmap"), "vmas.try_reserve(3)", "sys_mmap");
    let protect = only(mm, "sys_mprotect");
    let what = "sys_mprotect";
    before(&protect, "mprotect_check(", "drop_writer_privilege(", what);
    before(&protect, "plans.try_reserve(", "drop_writer_privilege(", what);
    let check = only(mm, "mprotect_check");
    at(&check, "mprotect_allowed(", "mprotect_check");
    at(&check, "limits::DATA", "mprotect_check");
}
