//! Deferral ownership and self-test evidence for issue 891.
use std::{fs, path::PathBuf};
fn read(path: &str) -> String {
    fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap()
}
#[test]
fn daemon_is_cpu_local_and_checks_pending_after_park_publication() {
    let core = read("kernel/src/task/deferred_work.rs");
    assert!(core.contains("kthread_run_on_cpu(worker,"));
    assert!(core.contains("WORKERS[current_cpu()].get()"));
    assert!(core.contains("kthread_park_if(|| posted() == 0)"));
    let kthread = read("kernel/src/task/kthread.rs");
    let park = kthread.split("pub fn kthread_park_if").nth(1).unwrap();
    assert!(park.find("parked.store(true").unwrap() < park.find("!should_park()").unwrap());
}
/// The boot thread keeps its CPU while it waits for the test threads.
#[test]
fn boot_tests_on_one_arm64_cpu_fail_before_they_wait() {
    let source = include_str!("../kernel/src/test_framework/executor.rs");
    let alone = source.find("cpus_online() < 2 {").unwrap();
    assert!(source[alone..].split("return 1;").next().unwrap().contains("[BOOT_TESTS:FAIL:ONE_CPU]"));
    assert!(alone < source.find("run_staged_tests(TestStage::SerialBoot)").unwrap());
    assert!(include_str!("../scripts/run-arm64-qemu.sh").contains("-smp 4"));
}
#[test]
fn oracle_requires_daemon_dispatch_and_guest_ticks() {
    let source = read("kernel/src/task/softirq_tests.rs");
    assert!(!source.contains("for _ in 0..100"));
    assert!(source.contains("dispatches > 0 && iterations >= TARGET_ITERATIONS"));
    assert!(source.contains("elapsed_ticks >= WAIT_TICKS"));
    assert!(source.contains("if !GUEST_DONE.load(Ordering::Acquire)"));
    assert!(source.contains("SOFTIRQ_DEFERRAL_ORACLE:"));
    assert!(source.contains("\"lost\""));
    assert!(source.contains("\"starved\""));
    // One ARM64 CPU cannot run the probe while it waits, so there it does not wait.
    let alone = source.split("cpus_online() > 1 {").nth(1).unwrap().split("while !GUEST_DONE").next().unwrap();
    assert!(alone.split("} else {").nth(1).unwrap().contains("GUEST_DONE.store(true"));
    assert!(!source.contains("ksoftirqd should have processed deferred softirqs"));
}
#[test]
fn scorers_require_oracle() {
    for path in ["docker/qemu/run-aarch64-boot-test-strict.sh", "docker/qemu/run-x86-boot-tests.sh", "scripts/x86-gate-verdict.sh"] {
        assert!(read(path).contains("score-softirq-deferral.py"), "{path}");
        assert!(read(path).contains("score-sigkill-teardown.py"), "{path}");
    }
}
#[test]
fn limit_wakes_daemon_and_counter_is_at_callback() {
    let source = read("kernel/src/task/deferred_work.rs");
    // What the limit does is run in tests/deferred_work_turns.rs. The end of an
    // interrupt unmasks, so a host cannot run it: it has the same shape.
    assert!(source.contains("self.turns_left[kind as usize] != 0"));
    let ends: Vec<_> = source.split("if posted() != 0 {").skip(1).map(|end| end.split('}').next().unwrap()).collect();
    assert_eq!(ends.iter().filter(|end| end.contains("wake_worker();")).count(), 2);
    let interrupt = source.split("fn run_deferred_after_interrupt()").nth(1).unwrap().split("fn wake_worker").next().unwrap();
    assert!(interrupt.contains("while round.next().is_some() {"));
    let daemon = source.split("fn worker()").nth(1).unwrap().split("pub fn init_deferred_work").next().unwrap();
    assert!(daemon.contains("run_round(true)"));
    let pass = source.split("fn run(&mut self)").nth(1).unwrap().split("fn run_round").next().unwrap();
    assert!(pass.contains("if self.in_worker && kind == DeferredKind::Probe {"));
    assert!(pass.find("WORKER_PROBE_DISPATCHES.increment();").unwrap() < pass.find("handler(kind);").unwrap());
}
#[test]
fn scorer_rejects_forged_ok_and_reports_starvation_separately() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let result = std::process::Command::new("python3").current_dir(root)
        .args(["-c", r#"
import importlib.util
spec=importlib.util.spec_from_file_location('score','scripts/score-softirq-deferral.py')
m=importlib.util.module_from_spec(spec);spec.loader.exec_module(m)
def line(ticks=2,dispatches=5,iterations=25,verdict='ok',ns=15000000000):
    return f'[SOFTIRQ_DEFERRAL_ORACLE:arch=x86:cpu=0:budget_ticks=250:wait_ticks={ticks}:wait_ns={ns}:dispatches={dispatches}:iterations={iterations}:verdict={verdict}]'
assert m.score(line())[0] == 0
assert m.score(line(dispatches=0))[0] == 1
assert m.score(line(iterations=24))[0] == 1
assert m.score(line(verdict='lost'))[0] == 1
assert m.score(line(ticks=2,dispatches=0,verdict='starved'))[0] == 2
for ns in (0, 123, 14999999999):
    assert m.score(line(dispatches=0,iterations=10,verdict='starved',ns=ns))[0] == 1
assert m.score(line(dispatches=0,iterations=10,verdict='starved',ns=15000000001))[0] == 2
assert m.score(line(ticks=250,dispatches=0,verdict='starved'))[0] == 1
alone = line(ticks=0,dispatches=0,iterations=0,verdict='one_cpu',ns=0)
assert m.score(alone.replace('x86', 'aarch64'))[0] == 2
assert m.score(alone)[0] == 1
assert m.score(line(verdict='one_cpu').replace('x86', 'aarch64'))[0] == 1
assert m.score('')[0] == 1
assert m.score(line()+'\n'+line())[0] == 1
"#]).status().unwrap();
    assert!(result.success());
}
#[test]
fn park_final_check_and_unpark_flag_share_scheduler_serialization() {
    let source = read("kernel/src/task/kthread.rs");
    let park = source.split("pub fn kthread_park_if").nth(1).unwrap().split("pub fn kthread_unpark").next().unwrap();
    // The park reads the flag and blocks in one hold of its CPU's run-queue
    // lock (`with_current`). On x86-64 the unpark stores the flag and then
    // wakes under the lock of the CPU that owns the thread
    // (`unblock_thread`), the park's own: a park that read the flag before
    // the store is blocked by the time the wake gets that lock. Elsewhere the
    // store and the wake take the whole scheduler, which includes that lock.
    let block = park.split("scheduler::with_current(|sched| {").nth(1).unwrap();
    assert!(block.find("parked.load(Ordering::Acquire)").unwrap() < block.find("sched.block_current()").unwrap());
    let wake = source.split("pub fn kthread_unpark").nth(1).unwrap().split("/// Test-only").next().unwrap();
    let x86 = wake.split("#[cfg(target_arch = \"x86_64\")]").nth(1).unwrap().split("#[cfg(not(target_arch").next().unwrap();
    assert!(x86.find("parked.store(false").unwrap() < x86.find("scheduler::unblock_thread(").unwrap());
    let other = wake.split("#[cfg(not(target_arch = \"x86_64\"))]").nth(1).unwrap();
    assert!(other.find("scheduler::with_scheduler(|sched| {").unwrap() < other.find("parked.store(false").unwrap());
}
#[test]
fn boot_cpu_daemon_is_published_only_after_boot_preemption_pin_is_released() {
    let core = read("kernel/src/task/deferred_work.rs");
    assert!(core.contains("cpu == 0 && crate::per_cpu_aarch64::context_count() != 0"));
    let main = read("kernel/src/main_aarch64.rs");
    let release = main.split("fn release_boot_preempt_pin()").nth(1).unwrap()
        .split("\n}\n").next().unwrap();
    assert!(release.find("preemption_release();").unwrap() < release.find("start_deferred_workers();").unwrap());
    // Since E2.4 (design §6) the production continuation hands PID 1 to the
    // init-loader kernel thread, then drops the pin once and becomes CPU 0's
    // idle loop, as the testing continuation does.
    let handoff = main.split("kthread_run(run_init_loader").nth(1).unwrap()
        .split("fn run_init_loader").next().unwrap();
    assert_eq!(handoff.matches("release_boot_preempt_pin();").count(), 1);
    assert!(handoff.find("release_boot_preempt_pin();").unwrap() < handoff.find("\"wfi\"").unwrap());
}

#[test]
fn strict_gate_preserves_starvation_status() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    assert!(std::process::Command::new("python3").current_dir(root)
        .arg("scripts/test-softirq-strict-status.py").status().unwrap().success());
}

#[test]
fn softirq_reexport_is_rustfmt_clean() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    assert!(std::process::Command::new("rustfmt").current_dir(root)
        .args(["--check", "--edition", "2021", "--config", "skip_children=true", "kernel/src/task/mod.rs"])
        .status().unwrap().success());
}
