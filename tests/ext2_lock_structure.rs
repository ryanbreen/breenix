//! #728 ext2 lock-discipline structural ratchet (review finding B5).
//!
//! Census-shaped, not line-pinned: every check below re-derives its target
//! text from the live source (function bodies, cfg arms, `impl Drop`
//! blocks) via a small comment/string-aware scanner, the same technique
//! `tests/exec_lock_order_structure.rs` uses, so a rename or reformat does
//! not silently defeat the ratchet the way a byte/line-offset pin would.
//! Every positive property below has a matching `negative_*` test proving
//! the validator actually reddens when the property it protects is
//! violated — mutation-proven, not merely "runs and returns Ok on main".
//!
//! Properties pinned here, each an explicit condition from the #728 review
//! round 2 (`B5`) or the precheck it closes:
//!   1. The two park-capable acquisition paths (`ext2_acquire`,
//!      `ext2_acquire_write`) are gated by `ext2_lock_can_sleep()` and keep
//!      a spin fallback for when it returns false (C1).
//!   2. x86 syscalls can still park, while an IRQ-masked caller is refused
//!      (C3). Since E2.2, `ext2_lock_can_sleep()` is the park contract's
//!      decision (`task::park::sleepable_braked`), so this is pinned there.
//!      Since E2.7 (#3321) x86 syscalls run with interrupts enabled:
//!      `rust_syscall_handler` enables them after kill custody opens and
//!      before it dispatches (B1: without that, x86 syscalls ran with IF=0
//!      and could not park), a syscall's park baseline records IRQs
//!      unmasked on both architectures, and `classify` refuses a masked
//!      context whose baseline does not mask them.
//!   3. `Ext2ReadGuard`/`Ext2WriteGuard::drop` release the inner guard
//!      before waking waiters — `EXT2_STATE` released before `WAITQUEUE`
//!      is touched (C9).
//!   4. The acquisition paths use only `prepare_to_wait_checked`, never the
//!      untimed `prepare_to_wait` (C6).
//!   5. `is_mounted`/`is_home_mounted`/`home_mount_id` are routed through
//!      the park-capable accessors, not a raw `ROOT_EXT2`/`HOME_EXT2`
//!      `.read()` (review finding M1).
//!
//! Added by the closure round to fix a blocking/major left open by the
//! round-2 review (`fix2-review.md`):
//!   6. `ext2_acquire` and `ext2_acquire_write` EACH individually call
//!      `prepare_to_wait_checked` — not merely somewhere in their combined
//!      bodies. Closes the M3 blind spot where deleting one function's
//!      entire park loop (keeping its can-sleep gate and spin fallback)
//!      still passed property 4 above because the *other* function's call
//!      satisfied it.
//!   7. No raw `_EXT2.read(` (as opposed to `.try_read()`) appears anywhere
//!      in the file, and exactly the two C5 mount-time `_EXT2.write(` sites
//!      exist — a file-wide census, not the three-function scope property 5
//!      uses, closing M3's second blind spot (a new raw `.read()`/`.write()`
//!      call site outside `is_mounted`/`is_home_mounted`/`home_mount_id`
//!      would not have been caught).
//!   8. The gate admits exactly one held level -- not `> 0` or `>= 1` --
//!      pinning the liveness dependency documented in `mod.rs` (review
//!      finding M2): a parked `BlockedOnIO` x86 thread can only be scheduled
//!      away via `can_schedule()`'s `context_count == 0` clause, which only
//!      `schedule_current_wait()`'s single release can reach from exactly 1.
//!      Since E2.2 that is `sleepable_braked`'s `baseline() == 1` with
//!      `classify`'s depth-equals-baseline rule.
//!
//! Added by the #748 second-best-fix round (x86 oracle pace is
//! pathological; this gives a park-path fact an early exit, not a
//! replacement for the full leg -- see `mod.rs`'s `ext2_record_park` doc
//! comment and `docker/qemu/run-ext2-lock-race-gate.sh`'s `--park-only`
//! flag):
//!   9. `ext2_acquire` and `ext2_acquire_write` EACH individually route
//!      their `Queued` arm through `ext2_record_park` rather than a bare
//!      `EXT2_LOCK_PARKS.fetch_add` -- mirroring property 6's per-function
//!      scope, so a future edit cannot silently drop the #748
//!      `EXT2_LOCK_PARK_FIRST` marker from one park loop while leaving it
//!      intact in the other.
//!
//! Added by the closure round (review finding F8: property 9 pins the
//! *routing* to `ext2_record_park` but was blind to deleting what that
//! routing actually depends on -- both gaps were confirmed open by a real-
//! source mutation that left property 9 green):
//!   10. `ext2_record_park` itself both calls `serial_println!` and prints
//!       the literal `EXT2_LOCK_PARK_FIRST` text -- catches deleting the
//!       marker print from inside the (still-called) helper, which
//!       property 9 cannot see since it only checks that callers reach
//!       `ext2_record_park`, not what `ext2_record_park` does once called.
//!   11. `run_one()` (`kernel/src/fs/ext2/lock_race.rs`) itself calls
//!       `ext2_reset_lock_park_first_marker()` -- catches the leg-scoping
//!       reset silently reverting to whole-boot-first semantics, which
//!       the other checks do not pin (the reset call lives outside
//!       `mod.rs`).
//!
//! Added with E2.2's park contract:
//!   12. `holder_fn()` and `contender_fn()` (`lock_race.rs`) hold a
//!       `park::Braked` guard and take no bare `preemption_hold()` -- the
//!       gate now admits only depth == baseline, so a bare brake turns the
//!       oracle's park path into a poll and a spin.

use std::fs;
use std::path::PathBuf;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn repo_text(relative: &str) -> String {
    fs::read_to_string(repo_root().join(relative))
        .unwrap_or_else(|_| panic!("read repository file {relative}"))
}

// ---------------------------------------------------------------------------
// Comment/string-aware source scanning (trimmed from
// tests/exec_lock_order_structure.rs's proven helpers).
// ---------------------------------------------------------------------------

fn code_mask(source: &str) -> Vec<bool> {
    let bytes = source.as_bytes();
    let mut mask = vec![true; bytes.len()];
    let mut line_comment = false;
    let mut block_comment_depth = 0usize;
    let mut string = false;
    let mut character = false;
    let mut raw_string_hashes: Option<usize> = None;
    let mut escaped = false;
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if line_comment {
            if byte == b'\n' {
                line_comment = false;
            } else {
                mask[index] = false;
            }
            index += 1;
            continue;
        }
        if block_comment_depth != 0 {
            mask[index] = false;
            if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
                mask[index + 1] = false;
                block_comment_depth += 1;
                index += 2;
            } else if byte == b'*' && bytes.get(index + 1) == Some(&b'/') {
                mask[index + 1] = false;
                block_comment_depth -= 1;
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if let Some(hashes) = raw_string_hashes {
            mask[index] = false;
            if byte == b'"'
                && bytes
                    .get(index + 1..index + 1 + hashes)
                    .is_some_and(|suffix| suffix.iter().all(|byte| *byte == b'#'))
            {
                for hash in 1..=hashes {
                    mask[index + hash] = false;
                }
                raw_string_hashes = None;
                index += hashes + 1;
            } else {
                index += 1;
            }
            continue;
        }
        if string || character {
            mask[index] = false;
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if (string && byte == b'"') || (character && byte == b'\'') {
                string = false;
                character = false;
            }
            index += 1;
            continue;
        }
        if byte == b'/' && bytes.get(index + 1) == Some(&b'/') {
            mask[index] = false;
            mask[index + 1] = false;
            line_comment = true;
            index += 2;
            continue;
        }
        if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
            mask[index] = false;
            mask[index + 1] = false;
            block_comment_depth = 1;
            index += 2;
            continue;
        }
        if byte == b'r' {
            let mut quote = index + 1;
            while bytes.get(quote) == Some(&b'#') {
                quote += 1;
            }
            if bytes.get(quote) == Some(&b'"') {
                mask[index..=quote].fill(false);
                raw_string_hashes = Some(quote - index - 1);
                index = quote + 1;
                continue;
            }
        }
        if byte == b'"' {
            mask[index] = false;
            string = true;
            index += 1;
            continue;
        }
        if byte == b'\'' {
            let plain_char = bytes.get(index + 2) == Some(&b'\'');
            let escaped_char =
                bytes.get(index + 1) == Some(&b'\\') && bytes.get(index + 3) == Some(&b'\'');
            if plain_char || escaped_char {
                mask[index] = false;
                character = true;
                index += 1;
                continue;
            }
        }
        index += 1;
    }
    mask
}

fn code_offsets(source: &str, mask: &[bool], needle: &str) -> Vec<usize> {
    source
        .match_indices(needle)
        .filter_map(|(offset, _)| mask.get(offset).copied().unwrap_or(false).then_some(offset))
        .collect()
}

fn identifier_byte(byte: u8) -> bool {
    byte == b'_' || byte.is_ascii_alphanumeric() || !byte.is_ascii()
}

fn identifier_offsets(source: &str, mask: &[bool], identifier: &str) -> Vec<usize> {
    let bytes = source.as_bytes();
    code_offsets(source, mask, identifier)
        .into_iter()
        .filter(|offset| {
            let end = *offset + identifier.len();
            !offset
                .checked_sub(1)
                .and_then(|before| bytes.get(before))
                .is_some_and(|byte| identifier_byte(*byte))
                && !bytes.get(end).is_some_and(|byte| identifier_byte(*byte))
        })
        .collect()
}

fn braced_block<'a>(source: &'a str, mask: &[bool], start: usize) -> Option<&'a str> {
    let bytes = source.as_bytes();
    let open = (start..bytes.len()).find(|index| mask[*index] && bytes[*index] == b'{')?;
    let mut depth = 0usize;
    for index in open..bytes.len() {
        if !mask[index] {
            continue;
        }
        match bytes[index] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&source[start..index + 1]);
                }
            }
            _ => {}
        }
    }
    None
}

/// Extract a top-level `fn NAME(...) { ... }` body (brace-depth aware, so
/// nested braces inside the body don't truncate it early).
fn function_body<'a>(source: &'a str, name: &str) -> &'a str {
    let plain_marker = format!("fn {name}(");
    let generic_marker = format!("fn {name}<");
    let mask = code_mask(source);
    let start = [
        code_offsets(source, &mask, &plain_marker)
            .into_iter()
            .next(),
        code_offsets(source, &mask, &generic_marker)
            .into_iter()
            .next(),
    ]
    .into_iter()
    .flatten()
    .min()
    .unwrap_or_else(|| panic!("missing function {name}"));
    braced_block(source, &mask, start).unwrap_or_else(|| panic!("unterminated function {name}"))
}

/// The braced block immediately following the first occurrence of `marker`
/// (an `impl ... for ...` header or a `#[cfg(...)]` attribute) in `source`.
fn block_after<'a>(source: &'a str, marker: &str) -> &'a str {
    let mask = code_mask(source);
    let start = code_offsets(source, &mask, marker)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("missing {marker}"));
    braced_block(source, &mask, start).unwrap_or_else(|| panic!("unterminated block after {marker}"))
}

// ---------------------------------------------------------------------------
// Validators — each takes an isolated source fragment and a Result, so the
// negative tests below can exercise them directly against hand-mutated
// fragments without having to splice a mutation back into the whole file.
// ---------------------------------------------------------------------------

/// C1: a park-capable acquisition body must consult `ext2_lock_can_sleep()`
/// and retain a call to its spin fallback for when that gate is false.
fn validate_park_capable_with_spin_fallback(body: &str, spin_marker: &str) -> Result<(), String> {
    let mask = code_mask(body);
    if identifier_offsets(body, &mask, "ext2_lock_can_sleep").is_empty() {
        return Err("missing the ext2_lock_can_sleep() gate".to_string());
    }
    if code_offsets(body, &mask, spin_marker).is_empty() {
        return Err(format!("missing the spin fallback ({spin_marker})"));
    }
    Ok(())
}

/// E2.2: the gate asks the park contract and does not decide by hand.
fn validate_gate_is_park_contract(fn_body: &str) -> Result<(), String> {
    let mask = code_mask(fn_body);
    if identifier_offsets(fn_body, &mask, "sleepable_braked").is_empty() {
        return Err("the gate no longer asks the park contract (task::park::sleepable_braked)".to_string());
    }
    // Substrings, so `arch_interrupts_enabled` and the like count too.
    for by_hand in ["context_count", "interrupts_enabled", "in_irq_context"] {
        if !code_offsets(fn_body, &mask, by_hand).is_empty() {
            return Err(format!("the gate decides by hand again ({by_hand})"));
        }
    }
    Ok(())
}

/// B1/C3 at the park contract (since E2.7, #3321): the x86 syscall handler
/// enables interrupts after kill custody opens and before it dispatches, with
/// no masking call between that enable and the dispatch, so an x86 syscall is
/// not IF=0 and can park (review B1); a syscall's baseline
/// records IRQs unmasked, so a masked context inside a syscall is not
/// admitted on either architecture; and a masked context is refused when its
/// baseline does not mask IRQs, so an IRQ-masked caller is (C3).
fn validate_irq_rule(enter_syscall: &str, x86_handler: &str, classify: &str) -> Result<(), String> {
    let mask = code_mask(x86_handler);
    let custody = code_offsets(x86_handler, &mask, "KillCustody::enter_syscall").into_iter().next();
    let dispatch = code_offsets(x86_handler, &mask, "let result = match").into_iter().next();
    let last_enable = match (custody, dispatch) {
        (Some(custody), Some(dispatch)) => code_offsets(x86_handler, &mask, "interrupts::enable()")
            .into_iter()
            .filter(|offset| custody < *offset && *offset < dispatch)
            .last(),
        _ => None,
    };
    let Some(enable) = last_enable else {
        return Err(
            "the x86 syscall handler no longer enables interrupts between kill custody and the \
             dispatch: every x86 syscall runs with IF=0 (syscall/entry.asm's cli) again, so the \
             park path is unreachable from x86 syscalls (#728 review round-2 B1, E2.7)"
                .to_string(),
        );
    };
    // Review of #3531: a mask after the enable (a disable call, a masking
    // closure around the dispatch, inline asm such as `cli`) puts the
    // dispatch back at IF=0. Substrings, so `arch_disable_interrupts`,
    // `disable_irq` and `mask_irqs` count too.
    const MASKING: &[&str] = &["disable", "without_interrupts", "mask_irq", "lock_irq", "block_irq", "asm!"];
    let remasked = |masking: &str| {
        format!(
            "the x86 syscall handler masks interrupts again ({masking}) between the enable and \
             the dispatch's arm bodies: the syscall runs with IF=0, so the park path is \
             unreachable from x86 syscalls (#728 review round-2 B1, E2.7; review of #3531)"
        )
    };
    let dispatch = dispatch.unwrap_or(enable);
    let between = &x86_handler[enable + "interrupts::enable()".len()..dispatch];
    let between_mask = &mask[enable + "interrupts::enable()".len()..dispatch];
    for masking in MASKING {
        if !code_offsets(between, between_mask, masking).is_empty() {
            return Err(remasked(masking));
        }
    }
    // Follow-up review of #3531: the dispatch match's scrutinee and its arm
    // guards also run before an arm body, so they are scanned too, parsed
    // with syn to find where the scrutinee ends.
    #[derive(Default)]
    struct Dispatch(Option<syn::ExprMatch>);
    impl<'ast> syn::visit::Visit<'ast> for Dispatch {
        fn visit_local(&mut self, local: &'ast syn::Local) {
            if let (None, syn::Pat::Ident(name), Some(init)) = (&self.0, &local.pat, &local.init) {
                if let (true, syn::Expr::Match(dispatch)) = (name.ident == "result", &*init.expr) {
                    self.0 = Some(dispatch.clone());
                }
            }
            syn::visit::visit_local(self, local);
        }
    }
    // `function_body` text runs from `fn NAME(` through the closing brace.
    let handler: syn::ItemFn = syn::parse_str(x86_handler)
        .map_err(|error| format!("cannot parse the x86 syscall handler: {error}"))?;
    let mut found = Dispatch::default();
    syn::visit::Visit::visit_block(&mut found, &handler.block);
    let dispatch = found.0.ok_or("the x86 syscall handler has no `let result = match` dispatch")?;
    let mut before_bodies = vec![quote::ToTokens::to_token_stream(&dispatch.expr).to_string()];
    before_bodies.extend(dispatch.arms.iter().filter_map(|arm| {
        arm.guard.as_ref().map(|(_, guard)| quote::ToTokens::to_token_stream(guard).to_string())
    }));
    for tokens in before_bodies {
        let compact: String = tokens.chars().filter(|c| !c.is_whitespace()).collect();
        if let Some(masking) = MASKING.iter().find(|masking| compact.contains(*masking)) {
            return Err(remasked(masking));
        }
    }
    let mask = code_mask(enter_syscall);
    let stores = code_offsets(enter_syscall, &mask, "baseline_irqs_masked.store(");
    let unmasked = code_offsets(enter_syscall, &mask, "baseline_irqs_masked.store(false, Ordering::Relaxed)");
    if unmasked.is_empty() || stores != unmasked {
        return Err(
            "syscall entry no longer records an unmasked IRQ baseline: syscalls run with \
             interrupts enabled on both architectures (E2.7), so a masked baseline would admit \
             an IRQ-masked park inside a syscall (C3)"
                .to_string(),
        );
    }
    let mask = code_mask(classify);
    if code_offsets(classify, &mask, "inputs.irqs_masked && !inputs.baseline_irqs_masked").is_empty() {
        return Err(
            "classify no longer refuses a masked context whose baseline does not mask IRQs: an \
             IRQ-masked caller (C3) is no longer provably refused"
                .to_string(),
        );
    }
    Ok(())
}

/// M2 at the park contract: exactly one level, the braked baseline.
fn validate_exactly_one_level(sleepable_braked: &str, classify: &str) -> Result<(), String> {
    let mask = code_mask(sleepable_braked);
    if code_offsets(sleepable_braked, &mask, "baseline() == 1").is_empty() {
        return Err(
            "sleepable_braked no longer requires the exact one-level baseline this gate's x86 \
             liveness argument depends on (review round-2 finding M2)"
                .to_string(),
        );
    }
    let mask = code_mask(classify);
    if code_offsets(classify, &mask, "if inputs.depth != inputs.baseline").is_empty() {
        return Err("classify no longer requires the depth to equal the baseline (exact, M2)".to_string());
    }
    Ok(())
}

/// C9: the guard's `Drop` must release the inner lock guard before it wakes
/// any parked waiter — `EXT2_STATE` must not be held across the
/// `WAITQUEUE` touch.
fn validate_release_before_wake(drop_body: &str) -> Result<(), String> {
    let mask = code_mask(drop_body);
    let release = code_offsets(drop_body, &mask, "self.inner = None")
        .into_iter()
        .next()
        .ok_or_else(|| "missing `self.inner = None` release in Drop".to_string())?;
    // A substring match on "wake_up" (not an identifier-bounded match) so
    // this covers both the broadcast wake_up() and the single-waiter
    // wake_up_one() the read side uses (review finding m1) -- either call
    // is a real wake, and both must come after the release.
    let wake = code_offsets(drop_body, &mask, "wake_up")
        .into_iter()
        .next()
        .ok_or_else(|| "missing a wake_up()/wake_up_one() call in Drop".to_string())?;
    if release < wake {
        Ok(())
    } else {
        Err(
            "wake_up() is reachable before `self.inner = None` releases the guard — a parked \
             waiter could observe EXT2_STATE held across the wake (C9's \
             EXT2_STATE -> WAITQUEUE -> SCHEDULER order)"
                .to_string(),
        )
    }
}

/// C6: only the timed, condition-checked `prepare_to_wait_checked` may be
/// used; the untimed `prepare_to_wait` is a lost-wake permanent hang on a
/// brand-new lock in a kernel with this project's own lost-wake history
/// (#584/#586/#589).
fn validate_checked_wait_used_exclusively(body: &str) -> Result<(), String> {
    let mask = code_mask(body);
    if identifier_offsets(body, &mask, "prepare_to_wait_checked").is_empty() {
        return Err("prepare_to_wait_checked() is never called".to_string());
    }
    // `identifier_offsets` requires both boundaries to be non-identifier
    // bytes, so a needle of "prepare_to_wait" does NOT match inside
    // "prepare_to_wait_checked" (the character following the needle there
    // is '_', an identifier byte) -- only a genuinely bare call matches.
    let bare = identifier_offsets(body, &mask, "prepare_to_wait");
    if bare.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "{} bare prepare_to_wait() call(s) alongside prepare_to_wait_checked() — only the \
             checked, timed variant may be used (C6, no untimed park)",
            bare.len()
        ))
    }
}

/// M1: a function must make `accessor_call` and must not take a raw
/// `spin::RwLock::read()` on `ROOT_EXT2`/`HOME_EXT2` — a raw `.read()` spins
/// non-yieldingly whenever a writer holds the upgradeable slot (`spin`'s
/// `try_read()` rejects new readers while UPGRADED is set), invisibly to the
/// gate because it bypasses `ext2_spin_wait` entirely.
fn validate_routed_through_accessor(body: &str, accessor_call: &str) -> Result<(), String> {
    let mask = code_mask(body);
    if code_offsets(body, &mask, accessor_call).is_empty() {
        return Err(format!("does not call {accessor_call}"));
    }
    if !code_offsets(body, &mask, "_EXT2.read(").is_empty() {
        return Err(
            "still calls a raw spin::RwLock .read() directly on ROOT_EXT2/HOME_EXT2 instead of \
             routing through the park-capable accessor (#728 review M1)"
                .to_string(),
        );
    }
    Ok(())
}

/// Closure-round property 6 (closes M3 blind spot 1): a single park-capable
/// function must itself call `prepare_to_wait_checked` — checked per
/// function, not on a combined body where a sibling function's call could
/// paper over this one's park loop having been deleted entirely.
fn validate_calls_checked_wait_itself(body: &str) -> Result<(), String> {
    let mask = code_mask(body);
    if identifier_offsets(body, &mask, "prepare_to_wait_checked").is_empty() {
        return Err("does not itself call prepare_to_wait_checked".to_string());
    }
    Ok(())
}

/// Closure-round property 7 (closes M3 blind spot 2): file-wide census, not
/// scoped to any particular function. No raw, non-yielding `_EXT2.read(`
/// may exist anywhere in the file (only `.try_read()`, which is a distinct
/// identifier — `_EXT2.read(` is not a substring of `_EXT2.try_read(`), and
/// exactly the two C5 mount-time `_EXT2.write(` initializers may exist —
/// any other raw write bypasses the park-capable write accessor.
fn validate_no_raw_ext2_rw_file_wide(source: &str) -> Result<(), String> {
    let mask = code_mask(source);
    if !code_offsets(source, &mask, "_EXT2.read(").is_empty() {
        return Err(
            "a raw spin::RwLock .read() on ROOT_EXT2/HOME_EXT2 exists somewhere in this file, \
             outside every park-capable accessor (#728 review M1/M3)"
                .to_string(),
        );
    }
    let write_sites = code_offsets(source, &mask, "_EXT2.write(").len();
    if write_sites != 2 {
        return Err(format!(
            "found {write_sites} raw _EXT2.write() call site(s), expected exactly 2 (the C5 \
             mount-time initializers) — any other count means a raw write was added or removed \
             outside the park-capable write accessor (#728 review M3)"
        ));
    }
    Ok(())
}


/// #748 property 9: a park-capable function must itself call
/// `ext2_record_park` (not a bare `EXT2_LOCK_PARKS.fetch_add`) in its
/// `Queued` arm, so the #748 `EXT2_LOCK_PARK_FIRST` marker fires the moment
/// either acquisition path actually parks. Checked per function (mirrors
/// property 6's per-function scope via `validate_calls_checked_wait_itself`)
/// so a future edit that restores a raw counter increment in one function
/// while leaving the other's `ext2_record_park` call intact cannot silently
/// drop the marker on a combined-body check.
fn validate_records_park_itself(body: &str) -> Result<(), String> {
    let mask = code_mask(body);
    if identifier_offsets(body, &mask, "ext2_record_park").is_empty() {
        return Err(
            "does not itself call ext2_record_park (the #748 first-park marker helper)"
                .to_string(),
        );
    }
    if !code_offsets(body, &mask, "EXT2_LOCK_PARKS.fetch_add").is_empty() {
        return Err(
            "calls EXT2_LOCK_PARKS.fetch_add directly instead of routing through \
             ext2_record_park -- this would silently drop the #748 EXT2_LOCK_PARK_FIRST marker"
                .to_string(),
        );
    }
    Ok(())
}

/// F8 property 10: `ext2_record_park` must both call `serial_println!` (as
/// real code, not merely mentioned in a comment -- hence `code_mask`) and
/// print the literal `EXT2_LOCK_PARK_FIRST` text. `.contains` (not
/// `code_offsets`) is deliberate for the second check: the marker text
/// lives inside a string literal, which `code_mask` masks OUT of "code" by
/// design (see the `string` arm above) -- `body` here is the raw,
/// unmasked source slice, so a direct substring search still finds it.
fn validate_record_park_prints_marker(body: &str) -> Result<(), String> {
    let mask = code_mask(body);
    if identifier_offsets(body, &mask, "serial_println").is_empty() {
        return Err(
            "does not itself call serial_println! -- the #748 EXT2_LOCK_PARK_FIRST marker \
             print would be silently gone even though ext2_record_park is still called"
                .to_string(),
        );
    }
    if !body.contains("EXT2_LOCK_PARK_FIRST") {
        return Err(
            "does not itself print the literal EXT2_LOCK_PARK_FIRST text -- a probe grepping \
             for it (docker/qemu/run-ext2-lock-race-gate.sh's --park-only) would find nothing \
             even though a park was recorded"
                .to_string(),
        );
    }
    Ok(())
}

/// F8 property 11: `run_one()` must itself call
/// `ext2_reset_lock_park_first_marker()` -- the #748 leg-scoping reset that
/// keeps the marker meaningful per race attempt instead of whole-boot-first.
fn validate_run_one_resets_park_marker(body: &str) -> Result<(), String> {
    let mask = code_mask(body);
    if identifier_offsets(body, &mask, "ext2_reset_lock_park_first_marker").is_empty() {
        return Err(
            "does not itself call ext2_reset_lock_park_first_marker() -- the #748 leg-scoping \
             reset would silently stop re-arming per race attempt, reverting to whole-boot- \
             first marker semantics"
                .to_string(),
        );
    }
    Ok(())
}

/// The #728 oracle's holder and contender must reach the park path. Since
/// E2.2 the gate admits only a context whose depth equals its recorded
/// baseline (`park::sleepable_braked`), so a worker that brakes with a bare
/// `preemption_hold()` sits at depth 1 over baseline 0: the holder polls, the
/// contenders spin, and `run_one` scores `no-park-observed`. The worker must
/// hold a `park::Braked` guard, which raises depth and baseline together.
fn validate_worker_holds_braked(body: &str) -> Result<(), String> {
    let mask = code_mask(body);
    if code_offsets(body, &mask, "park::Braked::new()").is_empty() {
        return Err(
            "does not hold a park::Braked guard -- the park contract refuses its level \
             (depth 1 over baseline 0), so the lock gate spins instead of parking"
                .to_string(),
        );
    }
    if !identifier_offsets(body, &mask, "preemption_hold").is_empty() {
        return Err(
            "takes a bare preemption_hold() brake -- the park contract refuses that level, \
             so the lock gate spins instead of parking"
                .to_string(),
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Positive tests — the real source satisfies every property.
// ---------------------------------------------------------------------------

#[test]
fn lock_race_holder_holds_a_braked_level() {
    let source = repo_text("kernel/src/fs/ext2/lock_race.rs");
    validate_worker_holds_braked(function_body(&source, "holder_fn")).unwrap();
}

#[test]
fn lock_race_contender_holds_a_braked_level() {
    let source = repo_text("kernel/src/fs/ext2/lock_race.rs");
    validate_worker_holds_braked(function_body(&source, "contender_fn")).unwrap();
}

#[test]
fn ext2_acquire_is_can_sleep_gated_with_a_spin_fallback() {
    let source = repo_text("kernel/src/fs/ext2/mod.rs");
    let body = function_body(&source, "ext2_acquire");
    validate_park_capable_with_spin_fallback(body, "spin_fallback").unwrap();
}

#[test]
fn ext2_acquire_write_is_can_sleep_gated_with_a_spin_fallback() {
    let source = repo_text("kernel/src/fs/ext2/mod.rs");
    let body = function_body(&source, "ext2_acquire_write");
    validate_park_capable_with_spin_fallback(body, "ext2_spin_wait_upgrade").unwrap();
}

#[test]
fn can_sleep_gate_is_the_park_contract() {
    let source = repo_text("kernel/src/fs/ext2/mod.rs");
    validate_gate_is_park_contract(function_body(&source, "ext2_lock_can_sleep")).unwrap();
}

#[test]
fn park_contract_keeps_the_irq_rule() {
    let park = repo_text("kernel/src/task/park.rs");
    let core = repo_text("kernel/src/task/park_core.rs");
    let handler = repo_text("kernel/src/syscall/handler.rs");
    validate_irq_rule(
        function_body(&park, "enter_syscall"),
        function_body(&handler, "rust_syscall_handler"),
        function_body(&core, "classify"),
    )
    .unwrap();
}

#[test]
fn read_guard_drop_releases_before_waking() {
    let source = repo_text("kernel/src/fs/ext2/mod.rs");
    let impl_block = block_after(&source, "impl Drop for Ext2ReadGuard");
    let drop_body = function_body(impl_block, "drop");
    validate_release_before_wake(drop_body).unwrap();
}

#[test]
fn write_guard_drop_releases_before_waking() {
    let source = repo_text("kernel/src/fs/ext2/mod.rs");
    let impl_block = block_after(&source, "impl Drop for Ext2WriteGuard");
    let drop_body = function_body(impl_block, "drop");
    validate_release_before_wake(drop_body).unwrap();
}

#[test]
fn acquisition_paths_use_only_the_checked_timed_wait() {
    let source = repo_text("kernel/src/fs/ext2/mod.rs");
    let combined = format!(
        "{}\n{}",
        function_body(&source, "ext2_acquire"),
        function_body(&source, "ext2_acquire_write")
    );
    validate_checked_wait_used_exclusively(&combined).unwrap();
}

/// The mount queries read the published mount IDs and take no guard, so they
/// can neither spin behind a writer nor report "not mounted" to a caller
/// whose acquisition a SIGKILL ended.
#[test]
fn is_mounted_is_home_mounted_and_home_mount_id_read_the_published_mount_id() {
    let source = repo_text("kernel/src/fs/ext2/mod.rs");
    validate_routed_through_accessor(function_body(&source, "is_mounted"), "ROOT_MOUNT_ID.load(")
        .unwrap();
    validate_routed_through_accessor(
        function_body(&source, "is_home_mounted"),
        "home_mount_id()",
    )
    .unwrap();
    validate_routed_through_accessor(
        function_body(&source, "home_mount_id"),
        "HOME_MOUNT_ID.load(",
    )
    .unwrap();
}

#[test]
fn ext2_acquire_itself_calls_checked_wait() {
    let source = repo_text("kernel/src/fs/ext2/mod.rs");
    validate_calls_checked_wait_itself(function_body(&source, "ext2_acquire")).unwrap();
}

#[test]
fn ext2_acquire_write_itself_calls_checked_wait() {
    let source = repo_text("kernel/src/fs/ext2/mod.rs");
    validate_calls_checked_wait_itself(function_body(&source, "ext2_acquire_write")).unwrap();
}

#[test]
fn no_raw_ext2_read_write_exists_file_wide() {
    let source = repo_text("kernel/src/fs/ext2/mod.rs");
    validate_no_raw_ext2_rw_file_wide(&source).unwrap();
}

#[test]
fn park_contract_admits_exactly_one_level() {
    let park = repo_text("kernel/src/task/park.rs");
    let core = repo_text("kernel/src/task/park_core.rs");
    validate_exactly_one_level(function_body(&park, "sleepable_braked"), function_body(&core, "classify")).unwrap();
}

#[test]
fn ext2_acquire_itself_calls_record_park() {
    let source = repo_text("kernel/src/fs/ext2/mod.rs");
    validate_records_park_itself(function_body(&source, "ext2_acquire")).unwrap();
}

#[test]
fn ext2_acquire_write_itself_calls_record_park() {
    let source = repo_text("kernel/src/fs/ext2/mod.rs");
    validate_records_park_itself(function_body(&source, "ext2_acquire_write")).unwrap();
}

#[test]
fn ext2_record_park_itself_prints_the_marker() {
    let source = repo_text("kernel/src/fs/ext2/mod.rs");
    validate_record_park_prints_marker(function_body(&source, "ext2_record_park")).unwrap();
}

#[test]
fn run_one_itself_resets_the_park_marker() {
    let source = repo_text("kernel/src/fs/ext2/lock_race.rs");
    validate_run_one_resets_park_marker(function_body(&source, "run_one")).unwrap();
}

// ---------------------------------------------------------------------------
// Negative tests — mutation-prove each validator actually reddens.
// ---------------------------------------------------------------------------

#[test]
fn negative_missing_can_sleep_gate_is_rejected() {
    let regressed = "{ if condition_a() { return spin_fallback(); } spin_fallback() }";
    let err = validate_park_capable_with_spin_fallback(regressed, "spin_fallback").unwrap_err();
    assert!(err.contains("ext2_lock_can_sleep"), "unexpected message: {err}");
}

#[test]
fn negative_missing_spin_fallback_is_rejected() {
    let regressed = "{ if ext2_lock_can_sleep() { park(); } unreachable!() }";
    let err =
        validate_park_capable_with_spin_fallback(regressed, "ext2_spin_wait_upgrade").unwrap_err();
    assert!(err.contains("spin fallback"), "unexpected message: {err}");
}

#[test]
fn negative_lock_race_worker_with_a_bare_brake_is_rejected() {
    let bare = "{ preemption_hold(); let guard = root_fs_read(); drop(guard); preemption_release(); }";
    let err = validate_worker_holds_braked(bare).unwrap_err();
    assert!(err.contains("park::Braked"), "unexpected message: {err}");
    let both = "{ let _level = crate::task::park::Braked::new(); preemption_hold(); }";
    let err = validate_worker_holds_braked(both).unwrap_err();
    assert!(err.contains("bare preemption_hold"), "unexpected message: {err}");
}

#[test]
fn negative_gate_deciding_by_hand_is_rejected() {
    let mutated = "fn ext2_lock_can_sleep() -> bool {\n    crate::per_cpu::context_count() == 1\n}";
    let err = validate_gate_is_park_contract(mutated).unwrap_err();
    assert!(err.contains("no longer asks"), "unexpected message: {err}");
    let mutated = "fn ext2_lock_can_sleep() -> bool {\n    crate::task::park::sleepable_braked() && crate::arch_interrupts_enabled()\n}";
    let err = validate_gate_is_park_contract(mutated).unwrap_err();
    assert!(err.contains("by hand again (interrupts_enabled)"), "unexpected message: {err}");
}

#[test]
fn negative_x86_syscall_without_interrupt_enable_is_rejected() {
    // The B1 regression at its new home: with no enable before the dispatch,
    // x86 syscalls run with IF=0 and an unmasked baseline refuses their
    // parks as IrqsMasked.
    let park = repo_text("kernel/src/task/park.rs");
    let core = repo_text("kernel/src/task/park_core.rs");
    let handler = repo_text("kernel/src/syscall/handler.rs");
    let real = function_body(&handler, "rust_syscall_handler");
    let anchor = "x86_64::instructions::interrupts::enable();";
    assert!(real.contains(anchor), "the mutation's anchor is absent from rust_syscall_handler");
    let dropped = real.replacen(anchor, "", 1);
    let err = validate_irq_rule(function_body(&park, "enter_syscall"), &dropped, function_body(&core, "classify"))
        .unwrap_err();
    assert!(err.contains("B1"), "unexpected message: {err}");
    // Enabling after the dispatch is just as unreachable.
    let late = format!("{}\n    {anchor}\n}}", dropped.trim_end().trim_end_matches('}'));
    let err = validate_irq_rule(function_body(&park, "enter_syscall"), &late, function_body(&core, "classify"))
        .unwrap_err();
    assert!(err.contains("B1"), "unexpected message: {err}");
}

#[test]
fn negative_x86_syscall_remasked_before_dispatch_is_rejected() {
    // Review of #3531: a mask between the enable and the dispatch puts the
    // syscall back at IF=0, the same B1 regression as a missing enable.
    let park = repo_text("kernel/src/task/park.rs");
    let core = repo_text("kernel/src/task/park_core.rs");
    let handler = repo_text("kernel/src/syscall/handler.rs");
    let real = function_body(&handler, "rust_syscall_handler");
    let anchor = "x86_64::instructions::interrupts::enable();";
    let dispatch = "let result = match";
    assert_eq!(real.matches(anchor).count(), 1, "the enable anchor in rust_syscall_handler");
    assert_eq!(real.matches(dispatch).count(), 1, "the dispatch anchor in rust_syscall_handler");
    let mut mutations: Vec<String> = [
        "x86_64::instructions::interrupts::disable();",
        "unsafe { crate::arch_disable_interrupts() };",
        "unsafe { core::arch::asm!(\"cli\") };",
    ]
    .iter()
    .map(|mask| real.replacen(anchor, &format!("{anchor}\n    {mask}"), 1))
    .collect();
    // Follow-up review of #3531: the mask inside the match scrutinee, which
    // runs before any arm.
    let scrutinee = "let result = match number {";
    assert_eq!(real.matches(scrutinee).count(), 1, "the dispatch scrutinee in rust_syscall_handler");
    mutations.push(real.replacen(scrutinee,
        "let result = match { x86_64::instructions::interrupts::disable(); number } {", 1));
    // And in an arm guard, which also runs before the arm body.
    mutations.push(real.replacen(scrutinee,
        "let result = match number {\n        _ if { x86_64::instructions::interrupts::disable(); false } => unreachable!(),", 1));
    // The dispatch run inside a masking closure.
    let wrapped = real.replacen(dispatch,
        &format!("x86_64::instructions::interrupts::without_interrupts(|| {{\n    {dispatch}"), 1);
    mutations.push(format!("{}\n    }})\n}}", wrapped.trim_end().trim_end_matches('}')));
    for mutated in &mutations {
        let err = validate_irq_rule(function_body(&park, "enter_syscall"), mutated, function_body(&core, "classify"))
            .expect_err("a mask between the enable and the dispatch passed");
        assert!(err.contains("B1"), "unexpected message: {err}");
    }
}

#[test]
fn negative_x86_syscall_baseline_masked_is_rejected() {
    // The pre-E2.7 baseline, now that x86 syscalls run with IRQs enabled:
    // a masked baseline would admit a park with IRQs masked inside a syscall.
    let core = repo_text("kernel/src/task/park_core.rs");
    let handler = repo_text("kernel/src/syscall/handler.rs");
    let enter = "fn enter_syscall() {\n    thread.park.baseline_irqs_masked.store(cfg!(target_arch = \"x86_64\"), Ordering::Relaxed);\n}";
    let err = validate_irq_rule(enter, function_body(&handler, "rust_syscall_handler"), function_body(&core, "classify"))
        .unwrap_err();
    assert!(err.contains("unmasked IRQ baseline"), "unexpected message: {err}");
}

#[test]
fn negative_masked_context_admitted_is_rejected() {
    let park = repo_text("kernel/src/task/park.rs");
    let handler = repo_text("kernel/src/syscall/handler.rs");
    let enter = function_body(&park, "enter_syscall");
    let classify = "fn classify(inputs: ContextInputs) -> ParkContext {\n    ParkContext::Sleepable\n}";
    let err = validate_irq_rule(enter, function_body(&handler, "rust_syscall_handler"), classify).unwrap_err();
    assert!(err.contains("C3"), "unexpected message: {err}");
}

#[test]
fn negative_wake_before_release_is_rejected() {
    let mutated = "fn drop(&mut self) {\n    self.waiters.wake_up();\n    self.inner = None;\n}";
    let err = validate_release_before_wake(mutated).unwrap_err();
    assert!(err.contains("wake_up"), "unexpected message: {err}");
}

#[test]
fn negative_missing_release_in_drop_is_rejected() {
    let mutated = "fn drop(&mut self) {\n    self.waiters.wake_up();\n}";
    let err = validate_release_before_wake(mutated).unwrap_err();
    assert!(err.contains("self.inner = None"), "unexpected message: {err}");
}

#[test]
fn negative_bare_prepare_to_wait_is_rejected() {
    let mutated = "{ waiters.prepare_to_wait_checked(state, None, cond); \
                     waiters.prepare_to_wait(state); }";
    let err = validate_checked_wait_used_exclusively(mutated).unwrap_err();
    assert!(err.contains("bare prepare_to_wait"), "unexpected message: {err}");
}

#[test]
fn negative_never_using_checked_wait_is_rejected() {
    let mutated = "{ waiters.prepare_to_wait(state); }";
    let err = validate_checked_wait_used_exclusively(mutated).unwrap_err();
    assert!(err.contains("never called"), "unexpected message: {err}");
}

#[test]
fn negative_raw_read_regression_is_rejected() {
    // A regression that reintroduces a raw .read() alongside the accessor
    // call must still be rejected -- the accessor call alone is not
    // sufficient proof the raw, blocking-spin path is gone.
    let regressed = "{\n    let _ = root_fs_read();\n    ROOT_EXT2.read().is_some()\n}";
    let err = validate_routed_through_accessor(regressed, "root_fs_read()").unwrap_err();
    assert!(err.contains("raw spin::RwLock"), "unexpected message: {err}");

    let regressed_home =
        "{\n    let _ = home_fs_read();\n    HOME_EXT2.read().as_ref().map(|fs| fs.mount_id)\n}";
    let err_home = validate_routed_through_accessor(regressed_home, "home_fs_read()").unwrap_err();
    assert!(err_home.contains("raw spin::RwLock"), "unexpected message: {err_home}");
}

#[test]
fn negative_missing_accessor_call_is_rejected() {
    let regressed = "{\n    true\n}";
    let err = validate_routed_through_accessor(regressed, "root_fs_read()").unwrap_err();
    assert!(err.contains("does not call"), "unexpected message: {err}");
}

#[test]
fn negative_park_loop_deleted_from_one_function_is_rejected() {
    // The exact M3 blind spot: ext2_acquire's park loop deleted entirely
    // while keeping the can-sleep gate and the spin fallback. Property 1
    // (validate_park_capable_with_spin_fallback) does not catch this —
    // both identifiers it checks for are still present — but property 6
    // does, because ext2_acquire itself no longer calls
    // prepare_to_wait_checked.
    let regressed = r#"
fn ext2_acquire<T>() -> T {
    if ext2_lock_can_sleep() {
        // park loop deleted
    }
    spin_fallback()
}
"#;
    validate_park_capable_with_spin_fallback(regressed, "spin_fallback").unwrap();
    let err = validate_calls_checked_wait_itself(regressed).unwrap_err();
    assert!(
        err.contains("does not itself call"),
        "unexpected message: {err}"
    );
}

#[test]
fn negative_raw_read_added_outside_the_three_functions_is_rejected() {
    // The exact M3 blind spot: validate_routed_through_accessor only ever
    // sees the body of whichever function it's handed, so a brand-new raw
    // .read() call added to some OTHER function in the file (not
    // is_mounted/is_home_mounted/home_mount_id) is invisible to it. The
    // file-wide census (property 7) catches this because it scans the
    // whole file, not one function's body.
    let source = "fn some_new_helper() -> bool {\n    ROOT_EXT2.read().is_some()\n}\n";
    let err = validate_no_raw_ext2_rw_file_wide(source).unwrap_err();
    assert!(err.contains("raw spin::RwLock"), "unexpected message: {err}");
}

#[test]
fn negative_third_raw_write_site_is_rejected() {
    let source = "*ROOT_EXT2.write() = Some(fs);\n*HOME_EXT2.write() = Some(fs);\n\
                  *ROOT_EXT2.write() = None;\n";
    let err = validate_no_raw_ext2_rw_file_wide(source).unwrap_err();
    assert!(err.contains("found 3 raw"), "unexpected message: {err}");
}

#[test]
fn negative_missing_raw_write_site_is_rejected() {
    let source = "*ROOT_EXT2.write() = Some(fs);\n";
    let err = validate_no_raw_ext2_rw_file_wide(source).unwrap_err();
    assert!(err.contains("found 1 raw"), "unexpected message: {err}");
}

#[test]
fn negative_baseline_weakened_to_at_least_one_is_rejected() {
    let core = repo_text("kernel/src/task/park_core.rs");
    let classify = function_body(&core, "classify");
    let mutated = "fn sleepable_braked() -> bool {\n    context() == ParkContext::Sleepable && baseline() >= 1\n}";
    let err = validate_exactly_one_level(mutated, classify).unwrap_err();
    assert!(err.contains("exact"), "unexpected message: {err}");
}

#[test]
fn negative_depth_above_baseline_admitted_is_rejected() {
    let park = repo_text("kernel/src/task/park.rs");
    let braked = function_body(&park, "sleepable_braked");
    let mutated = "fn classify(inputs: ContextInputs) -> ParkContext {\n    if inputs.depth < inputs.baseline { }\n}";
    let err = validate_exactly_one_level(braked, mutated).unwrap_err();
    assert!(err.contains("equal the baseline"), "unexpected message: {err}");
}

#[test]
fn negative_missing_record_park_call_is_rejected() {
    // The #748 marker helper call deleted entirely -- e.g. a park loop
    // rewritten to drop straight into schedule_current_wait() without
    // recording anything.
    let regressed = "{\n    if let Some(v) = try_acquire() { return v; }\n    spin_fallback()\n}";
    let err = validate_records_park_itself(regressed).unwrap_err();
    assert!(
        err.contains("does not itself call ext2_record_park"),
        "unexpected message: {err}"
    );
}

#[test]
fn negative_raw_fetch_add_instead_of_record_park_is_rejected() {
    // The exact #748 regression this property exists to catch: a future
    // edit reverts to the pre-#748 bare atomic increment, silently losing
    // the EXT2_LOCK_PARK_FIRST marker while every other #728 property
    // (checked-wait usage, can-sleep gating, spin fallback) stays intact.
    let regressed = "{\n    EXT2_LOCK_PARKS.fetch_add(1, Ordering::Relaxed);\n    \
                      ext2_schedule_current_wait();\n}";
    let err = validate_records_park_itself(regressed).unwrap_err();
    assert!(
        err.contains("does not itself call ext2_record_park"),
        "unexpected message: {err}"
    );
}

#[test]
fn negative_raw_fetch_add_alongside_record_park_is_rejected() {
    // A stray direct increment reintroduced alongside the (still-present)
    // ext2_record_park call would double-count EXT2_LOCK_PARKS -- the
    // second check exists specifically to catch this even though the first
    // (missing-call) branch above cannot.
    let regressed = "{\n    ext2_record_park(lock_name);\n    \
                      EXT2_LOCK_PARKS.fetch_add(1, Ordering::Relaxed);\n}";
    let err = validate_records_park_itself(regressed).unwrap_err();
    assert!(
        err.contains("instead of routing through ext2_record_park"),
        "unexpected message: {err}"
    );
}

#[test]
fn negative_marker_print_deleted_from_record_park_is_rejected() {
    // F8 Mutation B: the review's real-source mutation that deleted
    // `crate::serial_println!("EXT2_LOCK_PARK_FIRST ...")` from
    // ext2_record_park while leaving the fetch_add and the
    // compare_exchange-gated `if` intact -- property 9 alone stayed green
    // for this because it only checks that callers reach ext2_record_park,
    // not what the helper does once reached.
    let regressed = "{\n    let parks = EXT2_LOCK_PARKS.fetch_add(1, Ordering::Relaxed) + 1;\n    \
                      if EXT2_LOCK_PARK_FIRST_LOGGED\n        .compare_exchange(false, true, \
                      Ordering::Relaxed, Ordering::Relaxed)\n        .is_ok()\n    {\n        \
                      let _ = parks;\n    }\n}";
    let err = validate_record_park_prints_marker(regressed).unwrap_err();
    assert!(err.contains("serial_println"), "unexpected message: {err}");
}

#[test]
fn negative_marker_text_changed_is_rejected() {
    // The print call survives but the literal marker text a gate script
    // greps for does not -- e.g. a well-meaning rename that forgot to
    // update the probe side.
    let regressed = "{\n    crate::serial_println!(\"lock parked lock={} parks={}\", \
                      lock_name, 1);\n}";
    let err = validate_record_park_prints_marker(regressed).unwrap_err();
    assert!(
        err.contains("EXT2_LOCK_PARK_FIRST"),
        "unexpected message: {err}"
    );
}

#[test]
fn negative_run_one_reset_call_deleted_is_rejected() {
    // F8 Mutation C: the review's real-source mutation that deleted
    // `ext2_reset_lock_park_first_marker()` from run_one() -- silently
    // reverting the #748 leg-scoping half of this round to whole-boot-first
    // marker semantics, with nothing else in the ratchet pinning it.
    let regressed = "{\n    let holder = spawn_holder(is_home);\n    \
                      let contender = spawn_contender(is_home);\n    \
                      join_and_classify(holder, contender)\n}";
    let err = validate_run_one_resets_park_marker(regressed).unwrap_err();
    assert!(
        err.contains("ext2_reset_lock_park_first_marker"),
        "unexpected message: {err}"
    );
}

#[test]
fn code_mask_raw_string_close_preserves_next_byte() {
    // Check scanner correctness with a consistent live-code token.
    // Hash counts 0, 1, 2, and 3 are exercised directly here, not just 0 and 1.
    for fixture in [
        r##"r"x"serial_println!"##,
        r##"r#"x"#serial_println!"##,
        r####"r##"x"##serial_println!"####,
        r#####"r###"x"###serial_println!"#####,
    ] {
        let mask = code_mask(fixture);
        assert_eq!(code_offsets(fixture, &mask, "serial_println!"),
                   vec![fixture.find("serial_println!").unwrap()]);
    }
    // A skipped ordinary identifier byte stays true in the default mask.
    // A skipped raw opener instead changes lexical state: the embedded quote
    // closes an ordinary string, hiding the real token after the raw close.
    // Exercised at a 0-then-1 hash boundary and again at a 1-then-2 hash
    // boundary, so the compound-skip fix is checked past the smallest counts too.
    for fixture in [
        r###"r"x"r#"a"b"#serial_println!"###,
        r######"r#"x"#r##"a"b"##serial_println!"######,
    ] {
        let mask = code_mask(fixture);
        assert_eq!(code_offsets(fixture, &mask, "serial_println!"),
                   vec![fixture.find("serial_println!").unwrap()]);
    }
}
