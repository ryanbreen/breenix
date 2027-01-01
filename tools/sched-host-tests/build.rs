use std::{
    env, fs,
    path::{Path, PathBuf},
};

fn read(path: &Path) -> String {
    println!("cargo:rerun-if-changed={}", path.display());
    fs::read_to_string(path).unwrap()
}

fn inline_entry(source: &str, out: &Path) {
    let (_, retry) = source.split_once("fn lock_dispatch_from_task()").unwrap();
    let (retry, _) = retry.split_once("\n}\n").unwrap();
    let (before_asm, asm) = retry.split_once("        unsafe {").unwrap();
    let (_, after_asm) = asm.split_once("\n        }").unwrap();
    let retry = format!(
        "fn lock_dispatch_from_task(){before_asm}        retry_with_irqs_enabled();{after_asm}\n}}"
    );
    let (_, entry) = source
        .split_once("pub fn schedule_from_kernel() {")
        .unwrap();
    let (entry, _) = entry.split_once("    let sched = &mut guard;").unwrap();
    // The unavailable-scheduler exit is outside the case under test. The
    // fixture runs the production entry through acquisition, then observes
    // which CPU would be used for the dispatch transaction.
    let entry = entry.replace("super::irq_mask_account::", "irq_mask_account::").replace(
        "unsafe {\n                core::arch::asm!(\"msr daifclr, #3; isb\", options(nomem, nostack));\n            }",
        "restore_irqs();",
    );
    println!("cargo:rustc-check-cfg=cfg(feature, values(\"coreproof_mut_cpu_identity\"))");
    fs::write(
        out.join("inline_entry.rs"),
        format!("{retry}\nfn inline_entry() -> Option<usize> {{{entry}\n    let _ = saved_daif;\n    assert_eq!(cpu_id, (&mut guard).cpu());\n    Some(cpu_id)\n}}").replace("            return;", "            return None;"),
    ).unwrap();
}

// Compile the production operations verbatim with the ARM64 cfg selected.
// The fixture supplies the scheduler storage, CPU identity and device edges.
fn item<'a>(source: &'a str, signature: &str, end: &str) -> &'a str {
    let start = source
        .find(signature)
        .unwrap_or_else(|| panic!("missing {signature}"));
    let end = source[start..].find(end).unwrap() + end.len();
    &source[start..start + end]
}

fn queue_operations(kernel: &Path, out: &Path) {
    let rq = read(&kernel.join("task/scheduler/rq.rs"));
    let arm = read(&kernel.join("task/scheduler/rq/arm64.rs"));
    let scheduler = read(&kernel.join("task/scheduler.rs"));
    let mut code = String::new();
    for signature in ["const RQ_HELD:", "const RQ_PEER_WORK:", "const EXPIRY_WORK:", "const WAKE_WORK:"] {
        code.push_str(item(&rq, signature, ";"));
        code.push('\n');
    }
    let (_, liveness) = rq.split_once("liveness\n").unwrap();
    let (timer_publication, _) = liveness.split_once("/// Claim a due deadline of a CPU other").unwrap();
    code.push_str(timer_publication);
    for signature in [
        "pub(super) struct RqLock {",
        "impl RqLock {",
        "pub(super) fn try_lock_all(",
        "pub(super) fn lock_all(",
        "pub(super) fn unlock_all(",
        "pub(super) fn local(",
        "pub(super) fn refresh(",
        "fn publish_idle(",
        "pub(super) struct Held {",
        "impl Drop for Held {",
        "fn kick_owed(",
        "pub(super) fn try_dispatch(",
        "pub(super) fn try_remote(",
        "fn try_steal_lock(",
        "fn is_peer_candidate(",
        "fn has_peer_work(",
        "fn send_reschedule(",
        "enum Target {",
        "fn wake_target(",
        "fn place_woken(",
        "fn kick_queued(",
        "fn note_timer_pop(",
        "fn timer_entry_live(",
        "fn expire_heap(",
        "pub(super) fn expire_timers(",
        "pub(super) enum Wake {",
        "pub(super) enum Woken {",
        "pub(super) fn wake(",
        "pub(super) fn hold(",
        "pub(super) fn release_held_place(",
        "fn apply_wake(",
        "fn place_held(",
        "fn retain_affine(",
        "fn try_home(",
        "pub(super) fn apply_isr_wakeups(",
        "fn reclaim_stalled(",
        "fn steal_from(",
    ] {
        code.push_str(item(&rq, signature, "\n}"));
        code.push('\n');
    }
    // The current-thread read the return to EL0 makes, with the ARM64 cfg
    // selected on any host architecture.
    code.push_str(
        &item(&scheduler, "pub fn current_thread_id(", "\n}")
            .replace("#[cfg(not(target_arch = \"x86_64\"))]", ""),
    );
    code.push('\n');
    for signature in [
        "fn post_resched_arm64(",
        "fn request_resched_arm64(",
        "fn publish_wake(",
        "fn kick_wake_inbox(",
        "fn wake_inbox_advertised(",
        "fn retain_cpu_affine_test_thread(",
    ] {
        code.push_str(item(&scheduler, signature, "\n}"));
        code.push('\n');
    }
    // The boot-test CPU pin the boot oracles place their probes with.
    code.push_str(item(&scheduler, "static BOOT_TEST_CPU_AFFINITY:", "\n"));
    code.push('\n');
    code.push_str("impl Held {\n");
    for signature in [
        "    fn take(",
        "    pub(super) fn queue(",
        "    pub(super) fn state(",
        "    fn state_ref(",
        "    pub(super) fn heap(",
        "    fn publish(",
        "    pub(super) fn enqueue(",
    ] {
        code.push_str(item(&rq, signature, "\n    }"));
        code.push('\n');
    }
    code.push_str("}\n#[repr(transparent)]\n");
    code.push_str(item(&arm, "pub(crate) struct PivotToken(", ";"));
    code.push_str("\n");
    code.push_str(item(&arm, "pub(crate) struct Dispatch(", ";"));
    code.push_str("\nimpl Dispatch {\n");
    let (_, dispatch_methods) = arm.split_once("impl Dispatch {").unwrap();
    for signature in [
        "    pub(crate) fn try_local(",
        "    pub(crate) fn has_ready_work(",
        "    pub(crate) fn cpu(",
        "    pub(crate) fn into_pivot(",
        "    pub(crate) unsafe fn from_pivot(",
    ] {
        code.push_str(item(dispatch_methods, signature, "\n    }"));
        code.push('\n');
    }
    code.push_str("}\n");
    // The boot_tests build is the one whose CPU pin the boot oracles rely on,
    // so its arms are compiled in.
    fs::write(
        out.join("queue_operations.rs"),
        code.replace("#[cfg(target_arch = \"aarch64\")]", "")
            .replace("#[cfg(not(all(target_arch = \"aarch64\", feature = \"boot_tests\")))]", "#[cfg(any())]")
            .replace("#[cfg(target_arch = \"x86_64\")]", "#[cfg(any())]")
            .replace("#[cfg(all(target_arch = \"aarch64\", feature = \"boot_tests\"))]", "")
            .replace("#[cfg(feature = \"boot_tests\")]", "")
            .replace("super::post_resched_arm64", "post_resched_arm64")
            .replace("super::request_resched_arm64", "request_resched_arm64")
            .replace("super::idle_looks_again", "idle_looks_again")
            .replace("super::arm_own_deadline", "arm_own_deadline")
            .replace("super::retain_cpu_affine_test_thread", "retain_cpu_affine_test_thread")
            .replace("super::wake_inbox_advertised", "wake_inbox_advertised")
            .replace("super::ENQUEUE_OFFLINE_RECLAIMED", "ENQUEUE_OFFLINE_RECLAIMED"),
    )
    .unwrap();
}

/// What a pass takes of the threads that wait for the last pin, for ARM64.
fn unlinked_threads(kernel: &Path, out: &Path) {
    let scheduler = read(&kernel.join("task/scheduler.rs"));
    let batch = item(&scheduler, "const FREED_BATCH:", ";");
    let collect = item(&scheduler, "    fn collect_unlinked_threads(", "\n    }")
        .replace("#[cfg(target_arch = \"x86_64\")]", "#[cfg(any())]")
        .replace("#[cfg(target_arch = \"aarch64\")]", "");
    fs::write(out.join("unlinked_threads.rs"), format!("{batch}\nimpl Scheduler {{\n{collect}\n}}\n")).unwrap();
}

/// The pass that frees ended threads on x86-64, for that architecture.
fn reclamation(kernel: &Path, out: &Path) {
    let rq = read(&kernel.join("task/scheduler/rq.rs"));
    let batch = item(&rq, "const RECLAIM_BATCH:", ";");
    let in_use = item(&rq, "fn stack_in_use(", "\n}");
    let pass = item(&rq, "pub(super) fn reclaim(", "\n}");
    let code = format!("{batch}\n{in_use}\n{pass}\n").replace("crate::memory::kernel_stack::", "super::");
    fs::write(out.join("reclamation.rs"), code).unwrap();
}

fn main() {
    let kernel = PathBuf::from("../../kernel/src");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    unlinked_threads(&kernel, &out);
    reclamation(&kernel, &out);
    let source = read(&kernel.join("arch_impl/aarch64/context_switch.rs"));
    inline_entry(&source, &out);
    queue_operations(&kernel, &out);
    println!("cargo:rustc-check-cfg=cfg(feature, values(\"boot_tests\", \"ec0_fault_inject\"))");
}
