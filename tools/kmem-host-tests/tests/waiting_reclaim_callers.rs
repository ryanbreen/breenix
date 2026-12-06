//! DEV-275(3), review of #3582: the frame allocator's four callers that may
//! wait for reclaim each take the one waiting step, so a caller that drops
//! it fails this check. The step's behaviour is checked in `buddy_zones.rs`
//! (`a_block_request_waits_through_passes_that_free_no_block`); these
//! functions are kernel glue that host tests cannot run, so this reads them.

use std::path::{Path, PathBuf};
use syn::visit::Visit;

fn source(path: &str) -> syn::File {
    let path: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(path);
    syn::parse_file(&std::fs::read_to_string(&path).unwrap()).unwrap()
}

/// The functions named `name` in `file`, free or in an impl block.
fn functions<'a>(file: &'a syn::File, name: &str) -> Vec<&'a syn::Block> {
    let mut found = Vec::new();
    for item in &file.items {
        match item {
            syn::Item::Fn(function) if function.sig.ident == name => found.push(&*function.block),
            syn::Item::Impl(block) => {
                for item in &block.items {
                    if let syn::ImplItem::Fn(function) = item {
                        if function.sig.ident == name {
                            found.push(&function.block);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    found
}

/// The last path segments of the functions `block` calls, in order.
fn calls(block: &syn::Block) -> Vec<String> {
    struct Calls(Vec<String>);
    impl<'ast> Visit<'ast> for Calls {
        fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
            if let syn::Expr::Path(path) = &*call.func {
                if let Some(last) = path.path.segments.last() {
                    self.0.push(last.ident.to_string());
                }
            }
            syn::visit::visit_expr_call(self, call);
        }
    }
    let mut calls = Calls(Vec::new());
    calls.visit_block(block);
    calls.0
}

fn one(file: &syn::File, name: &str) -> Vec<String> {
    let found = functions(file, name);
    assert_eq!(found.len(), 1, "functions named {name}");
    calls(found[0])
}

/// A single frame, a block, a contiguous run and a heap request that ran
/// short of frames each go through `with_waiting_reclaim`; it hands
/// `retry_while_reclaiming` a pass that runs `waiting_pass` and a bound
/// from `reclaimable_frames`; and a pass runs the page cache's waiting pass
/// and asks each shrinker.
#[test]
fn every_waiting_caller_takes_the_one_waiting_step() {
    let frames = source("kernel/src/memory/frame_allocator.rs");
    let heap = source("kernel/src/memory/heap.rs");
    for (file, caller) in [(&frames, "allocate_claimed"), (&frames, "alloc_pages"), (&frames, "allocate_run"), (&heap, "allocate_or_reclaim")] {
        let calls = one(file, caller);
        assert!(calls.iter().any(|call| call == "with_waiting_reclaim"), "{caller} does not take the waiting step: {calls:?}");
        assert!(!calls.iter().any(|call| call == "reclaim_for_allocation"), "{caller} runs a pass of its own: {calls:?}");
    }
    let step = one(&frames, "with_waiting_reclaim");
    for needed in ["retry_while_reclaiming", "waiting_pass", "reclaimable_frames"] {
        assert!(step.iter().any(|call| call == needed), "with_waiting_reclaim does not call {needed}: {step:?}");
    }
    let pass = one(&frames, "waiting_pass");
    assert!(pass.iter().any(|call| call == "reclaim_for_allocation"), "waiting_pass does not walk a list: {pass:?}");
}

/// Each call `block` makes: the function's last path segment, and whether
/// an argument is the bare path `limit`.
fn calls_with_limit(block: &syn::Block) -> Vec<(String, bool)> {
    struct Calls(Vec<(String, bool)>);
    impl<'ast> Visit<'ast> for Calls {
        fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
            if let syn::Expr::Path(path) = &*call.func {
                if let Some(last) = path.path.segments.last() {
                    let limit = call.args.iter().any(|arg| matches!(arg, syn::Expr::Path(p) if p.path.is_ident("limit")));
                    self.0.push((last.ident.to_string(), limit));
                }
            }
            syn::visit::visit_expr_call(self, call);
        }
    }
    let mut calls = Calls(Vec::new());
    calls.visit_block(block);
    calls.0
}

/// DEV-280 (C), review of #3582: a waiting pass walks only the lists of the
/// zones its request can use. It walks the page cache and the block cache,
/// handing each walk the request's `limit`, and runs no shrinker from E1's
/// registry, whose page-cache shrinker scans every zone, so a DMA32 request
/// does not evict NORMAL's cache. Red at d3d570440, where `waiting_pass`
/// asked each shrinker in turn (`reclaim_frames_from_each`).
#[test]
fn a_waiting_pass_walks_only_the_zones_its_request_can_use() {
    let frames = source("kernel/src/memory/frame_allocator.rs");
    let found = functions(&frames, "waiting_pass");
    assert_eq!(found.len(), 1, "functions named waiting_pass");
    let pass = calls_with_limit(found[0]);
    for registry in ["reclaim_frames_from_each", "reclaim_each", "reclaim_frames", "reclaim"] {
        assert!(!pass.iter().any(|(call, _)| call == registry), "waiting_pass runs the registry's {registry}: {pass:?}");
    }
    let walks: Vec<_> = pass.iter().filter(|(call, _)| call == "reclaim_for_allocation").collect();
    assert_eq!(walks.len(), 2, "waiting_pass walks the page cache and the block cache: {pass:?}");
    assert!(walks.iter().all(|(_, limit)| *limit), "a walk is not handed the request's limit: {pass:?}");
}
