//! E2.6a (docs/plans/e2-sleepable-contexts.md §4.1, §8 "E2.6: lock types and
//! the validator"): the kernel's locks are the `sync::` types.
//!
//! * RAW: a census of the kernel source for spin's `Mutex` and `RwLock` (the
//!   types, their guards and their modules, by path or in a `use spin::{..}`
//!   group), outside `kernel/src/sync/`. Raw spin locks do not change the
//!   preemption depth, so a holder at depth 0 can be preempted while another
//!   task spins on the lock on the same CPU (#1394's class, §4.1). Each file
//!   that names one must be on the allowlist below, which holds the files E2.6b
//!   onward migrate by subsystem. An allowlisted file that no longer names one
//!   fails too, so the list only shrinks.
//! * INSTANCES: `IrqSafeMutex` is `sync::IrqSpinLock` and BreenFS's
//!   `MountLock` is built on `sync::SleepLock` (6a: "IrqSafeMutex and
//!   MountLock becoming instances").
//!
//! Red on the tree before E2.6a: `kernel/src/irq_safe_mutex.rs` wrapped a raw
//! `spin::Mutex` and is not on the allowlist, and neither instance held.
//!
//! Run: scripts/run-structure-tests.sh sync_lock_types_structure

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// The source with `//` and `/* */` comments and string literals blanked, so
/// prose that names a lock type is not code. Byte offsets are preserved.
fn code_only(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = bytes.to_vec();
    let mut i = 0;
    let blank = |out: &mut Vec<u8>, from: usize, to: usize| {
        for b in &mut out[from..to] {
            if *b != b'\n' {
                *b = b' ';
            }
        }
    };
    while i < bytes.len() {
        match bytes[i] {
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                let end = src[i..].find('\n').map_or(bytes.len(), |n| i + n);
                blank(&mut out, i, end);
                i = end;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let end = src[i + 2..].find("*/").map_or(bytes.len(), |n| i + 2 + n + 2);
                blank(&mut out, i, end);
                i = end;
            }
            b'"' => {
                let mut j = i + 1;
                while j < bytes.len() && bytes[j] != b'"' {
                    j += if bytes[j] == b'\\' { 2 } else { 1 };
                }
                let end = (j + 1).min(bytes.len());
                blank(&mut out, i, end);
                i = end;
            }
            b'\'' => {
                // A char literal ('x', '\n', '"'), not a lifetime ('a).
                let close = if bytes.get(i + 1) == Some(&b'\\') { i + 3 } else { i + 2 };
                if bytes.get(close) == Some(&b'\'') {
                    blank(&mut out, i, close + 1);
                    i = close + 1;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    String::from_utf8(out).unwrap()
}

/// Names that are spin's raw locks or reach them.
const RAW_NAMES: &[&str] = &[
    "Mutex",
    "MutexGuard",
    "RwLock",
    "RwLockReadGuard",
    "RwLockWriteGuard",
    "RwLockUpgradableGuard",
    "mutex",
    "rwlock",
];

fn ident_at(code: &str, at: usize) -> &str {
    let rest = &code[at..];
    let len = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(rest.len());
    &rest[..len]
}

/// Whether `code` names a raw spin lock: `spin::Mutex` and the like by path,
/// or one of `RAW_NAMES` inside a `spin::{ .. }` group.
fn names_raw_lock(code: &str) -> bool {
    let bytes = code.as_bytes();
    let mut at = 0;
    while let Some(off) = code[at..].find("spin::") {
        let start = at + off;
        at = start + "spin::".len();
        if start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
            continue;
        }
        if bytes.get(at) == Some(&b'{') {
            let end = code[at..].find('}').map_or(code.len(), |n| at + n);
            let group = &code[at + 1..end];
            if group
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .any(|word| RAW_NAMES.contains(&word))
            {
                return true;
            }
        } else if RAW_NAMES.contains(&ident_at(code, at)) {
            return true;
        }
    }
    false
}

/// Files outside `kernel/src/sync/` that name a raw spin lock.
fn raw_lock_files() -> BTreeSet<String> {
    let root = repo_root();
    let mut files = Vec::new();
    rust_files(&root.join("kernel/src"), &mut files);
    files
        .into_iter()
        .filter_map(|path| {
            let rel = path.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
            if rel.starts_with("kernel/src/sync/") {
                return None;
            }
            let code = code_only(&fs::read_to_string(&path).unwrap());
            let witness_lock = rel == "kernel/src/syscall/blocking_io_oracle.rs" && {
                let code = code.replace(char::is_whitespace, "");
                [".lock(", ".try_lock(", "FdKind::PipeWrite", "FdKind::FifoWrite"]
                    .iter().any(|pattern| code.contains(pattern))
            };
            (names_raw_lock(&code) || witness_lock).then_some(rel)
        })
        .collect()
}

/// The files that still use raw spin locks at E2.6a, by path under
/// `kernel/src/`. E2.6b onward removes entries as each subsystem migrates.
/// E2.7 removed `keyboard.rs` and `drivers/virtio/sound.rs`, whose locks
/// x86 interrupt handlers take (the ISR inventory below). DEV-61 removed
/// `drivers/ahci/mod.rs`: the R240 trial kernel c2e39f77 stalled before init
/// because the watchdog feeder, pinned to CPU 0 at depth 0, was preempted
/// while holding the raw `PORT_IO_LOCK`, and `boot_storage`, braked on the
/// same CPU, spun on that lock for 460 s.
const ALLOWLIST: &[&str] = &[
    "arch_impl/x86_64/ioapic.rs",
    "block/cache.rs",
    "block/install.rs",
    "block/memory_device.rs",
    "block/partition.rs",
    "block/ramdisk.rs",
    "block/write_policy.rs",
    "boot/console_start.rs",
    "console/display/linear.rs",
    "console/mod.rs",
    "console/replies.rs",
    "console/splash.rs",
    "console/vcs.rs",
    "drivers/bcm5720/mod.rs",
    "drivers/e1000/mod.rs",
    "drivers/fw_cfg.rs",
    "drivers/pci.rs",
    "drivers/rtl8139.rs",
    "drivers/virtio/block.rs",
    "drivers/virtio/block_mmio.rs",
    "drivers/virtio/gpu_mmio.rs",
    "drivers/virtio/input_mmio.rs",
    "drivers/virtio/net_legacy.rs",
    "drivers/virtio/rng.rs",
    "drivers/xhci/pointer.rs",
    "drivers/xhci/suite_replay.rs",
    "fs/breenfs/node_cache.rs",
    "fs/breenfs/node_events.rs",
    "fs/breenfs/vfs.rs",
    "fs/devfs/input.rs",
    "fs/devfs/mod.rs",
    "fs/devfs/screen_capture.rs",
    "fs/devptsfs/mod.rs",
    "fs/ext2/block_group.rs",
    "fs/ext2/directory_extension.rs",
    "fs/ext2/fault.rs",
    "fs/ext2/file.rs",
    "fs/ext2/live_inode.rs",
    "fs/ext2/mod.rs",
    "fs/ext2/mount_device.rs",
    "fs/ext2/reclaim.rs",
    "fs/flock.rs",
    "fs/locks.rs",
    "fs/namei.rs",
    "fs/procfs/mod.rs",
    "fs/ufs/file.rs",
    "fs/ufs/mod.rs",
    "fs/vfs/mod.rs",
    "fs/vfs/mount.rs",
    "gpu/compose.rs",
    "gpu/gk208/bulk.rs",
    "gpu/gk208/c2/runtime.rs",
    "gpu/gk208/ce/process.rs",
    "gpu/gk208/display_evidence.rs",
    "gpu/gk208/lock.rs",
    "gpu/gk208/presentation_trace.rs",
    "gpu/gk208/thermal/runtime.rs",
    "gpu/gk208/timing.rs",
    "gpu/mod.rs",
    "gpu/panic.rs",
    "gpu/svga/mod.rs",
    "graphics/arm64_fb.rs",
    "graphics/boot_ribbon.rs",
    "graphics/render_task.rs",
    "input/control.rs",
    "input/hardware.rs",
    "input/host/runtime.rs",
    "input/stream.rs",
    "interrupts.rs",
    "ipc/fd.rs",
    "ipc/fifo.rs",
    "ipc/pipe.rs",
    "ipc/stdin.rs",
    "logger.rs",
    "main_aarch64.rs",
    "memory/file_map.rs",
    "memory/frame_allocator.rs",
    "memory/heap.rs",
    "memory/kva.rs",
    "memory/large.rs",
    "memory/mod.rs",
    "memory/paging.rs",
    "net/arp.rs",
    "net/dhcp.rs",
    "net/mod.rs",
    "net/tcp.rs",
    "process/mod.rs",
    "process/process.rs",
    "random/mod.rs",
    "serial.rs",
    "serial_aarch64.rs",
    "serial_line.rs",
    "serial_writer.rs",
    "signal/timers.rs",
    "signal/types.rs",
    "socket/object.rs",
    "socket/tcp.rs",
    "socket/udp.rs",
    "syscall/blocking_io.rs",
    "syscall/epoll.rs",
    "syscall/fs.rs",
    "syscall/futex.rs",
    "syscall/handlers.rs",
    "syscall/metadata.rs",
    "syscall/multiplex.rs",
    "syscall/sched.rs",
    "task/cpu_progress.rs",
    "task/event_queue.rs",
    "task/exit_tally.rs",
    "task/kthread.rs",
    "task/process_task.rs",
    "task/scheduler.rs",
    "task/workqueue.rs",
    "test_control/point.rs",
    "test_control/resident_census.rs",
    "time/firmware_rtc.rs",
    "time/rtc.rs",
    "tls.rs",
    "tty/driver.rs",
    "tty/pty/mod.rs",
    "tty/pty/pair.rs",
    "window/pipeline.rs",
];

#[test]
fn raw_spin_locks_stay_on_the_shrinking_allowlist() {
    let found = raw_lock_files();
    let allowed: BTreeSet<String> = ALLOWLIST.iter().map(|rel| format!("kernel/src/{rel}")).collect();
    let new: Vec<_> = found.difference(&allowed).collect();
    let stale: Vec<_> = allowed.difference(&found).collect();
    assert!(
        new.is_empty(),
        "raw spin::Mutex or spin::RwLock outside kernel/src/sync/ in files not on the allowlist \
         (use sync::SpinLock, IrqSpinLock, SleepLock or SleepRwLock):\n  {}",
        new.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n  ")
    );
    assert!(
        stale.is_empty(),
        "allowlisted files that no longer name a raw spin lock (remove them from ALLOWLIST):\n  {}",
        stale.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n  ")
    );
}

fn code_of(rel: &str) -> String {
    code_only(&fs::read_to_string(repo_root().join(rel)).unwrap_or_default())
}

#[test]
fn packet_pool_provisioning_requires_an_unpublished_owner() {
    let code = code_of("kernel/src/net/packet.rs");
    check_packet_pool(&code);
}

#[test]
#[should_panic(expected = "the published pool must have no provisioning path")]
fn packet_pool_rejects_provisioning_after_frame() {
    let code = code_of("kernel/src/net/packet.rs");
    check_packet_pool(&format!(
        "{code}\nimpl<const P: usize> FramePool<P> {{ pub fn provision(&self, _: usize) {{}} }}"
    ));
}

#[test]
#[should_panic(expected = "publication must not reallocate the slot array (into_boxed_slice)")]
fn packet_pool_rejects_a_reallocating_publication() {
    let code = code_of("kernel/src/net/packet.rs")
        .replace("slots: self.slots.leak(),", "slots: self.slots.leak(), _boxed: self.slots.into_boxed_slice(),");
    check_packet_pool(&code);
}

#[test]
#[should_panic(expected = "unreviewed call .collect(")]
fn packet_pool_rejects_an_unreviewed_generic_call() {
    let code = code_of("kernel/src/net/packet.rs").replace(
        "pub fn capacity(&self) -> usize {",
        "pub fn capacity(&self) -> usize { let _ = self.slots.iter().collect::<Vec<_>>();",
    );
    check_packet_pool(&code);
}

fn check_packet_pool(code: &str) {
    let provision = code.split_once("fn provision(").expect("packet pool provisioning").1;
    assert!(provision.starts_with("&mut self,"), "provisioning must require exclusive access");
    let published = code.split_once("pub struct FramePool<").expect("published pool").1;
    assert!(!published.contains("fn provision("), "the published pool must have no provisioning path");
    for (at, _) in published.match_indices("impl") {
        let end = at + "impl".len();
        let bytes = published.as_bytes();
        if (at > 0 && is_ident(bytes[at - 1])) || bytes.get(end).is_some_and(|&b| is_ident(b)) {
            continue;
        }
        let rest = &published[end..];
        let Some(open) = rest.find(['{', ';']) else {
            continue;
        };
        let header = &rest[..open];
        if header.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).any(|word| word == "FramePool") {
            if let Some(body) = braced_body(&rest[open..]) {
                check_packet_pool_calls(body);
            }
        }
    }
    let reserve = fn_bodies(code, "provision")[0];
    assert_eq!(reserve.matches(".try_reserve_exact(").count(), 1, "reserve packet slots exactly once");
    assert!(reserve.find(".try_reserve_exact(") < reserve.find("while "), "reserve slots before DMA runs");
    // Publication leaks the reserved Vec in place (#3428, ef4571f7d): the
    // slice is exactly the provisioned slots, and `finish` makes no
    // reallocating call after DMA backing exists, so a partial pool cannot
    // fail or move at publication.
    let finish = fn_bodies(code, "finish")[0];
    assert!(
        finish.contains("slots: self.slots.leak(),"),
        "the published slot slice must be the reserved Vec leaked in place"
    );
    for realloc in ["into_boxed_slice", "shrink_to", "Box::", "to_vec", "collect", "clone", "extend", "push"] {
        assert!(!finish.contains(realloc), "publication must not reallocate the slot array ({realloc})");
    }
}

fn check_packet_pool_calls(pool: &str) {
    // RX and TCP callers already hold queue or connection locks. Limit
    // published operations to atomics, slice iteration and local helpers
    // checked here, including methods added under a new name.
    const CALLS: &[&str] = &[
        "AtomicU64::new", "AtomicUsize::new", "Frame", "Some",
        "self.capacity", "self.progress_slot", "self.progress_start",
        "self.shared_slots", "self.take_from", "self.slots.len",
        "self.cursor.fetch_add", "slot.refs.load", "slot.refs.compare_exchange",
        "slot_owner.load", "slot_owner.store", ".compare_exchange", ".len", ".iter", ".chain",
        ".find_map", ".is_ok", ".any", ".min", ".zip", ".is_none", ".is_some", ".filter", ".ok",
    ];
    for (at, _) in pool.match_indices("fn ") {
        let name = ident_at(pool, at + "fn ".len());
        for body in fn_bodies(pool, name) {
            for (at, separator) in body.match_indices(['(', '!']) {
                let before = without_call_generics(body[..at].trim_end());
                let call = before.rsplit(|c: char| {
                    !(c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '.'))
                }).next().unwrap();
                // Parentheses also group expressions and patterns. A macro
                // invocation, a qualified call or a new helper needs review.
                if separator == "!" && !body[at + 1..].trim_start().starts_with(['(', '[', '{']) {
                    continue;
                }
                let qualified = call.trim_start_matches(':').trim_start_matches("..");
                let method = qualified.rsplit_once('.').map(|(_, name)| name);
                assert!(
                    matches!(qualified, "" | "if" | "for" | "return" | "let") ||
                    (separator == "(" && (CALLS.contains(&qualified)
                        || method.is_some_and(|name| CALLS.iter().any(|allowed| allowed.strip_prefix('.') == Some(name))))),
                    "FramePool::{name} reaches unreviewed call {call}{separator} from a published pool"
                );
            }
        }
    }
}

// Walk back over a trailing turbofish, including nested type arguments.
fn without_call_generics(before: &str) -> &str {
    if !before.ends_with('>') {
        return before;
    }
    let bytes = before.as_bytes();
    let mut angles = 1;
    let mut delimiters = 0;
    for (at, &byte) in bytes[..bytes.len() - 1].iter().enumerate().rev() {
        match byte {
            b')' | b']' | b'}' => delimiters += 1,
            b'(' | b'[' | b'{' => {
                if delimiters == 0 {
                    break;
                }
                delimiters -= 1;
            }
            b'>' if delimiters == 0 && (at == 0 || bytes[at - 1] != b'-') => angles += 1,
            b'<' if delimiters == 0 => {
                angles -= 1;
                if angles == 0 {
                    return before[..at].trim_end().strip_suffix("::").map_or(before, str::trim_end);
                }
            }
            _ => {}
        }
    }
    before
}

#[test]
fn irq_safe_mutex_is_an_irq_spin_lock() {
    let code = code_of("kernel/src/irq_safe_mutex.rs").replace(char::is_whitespace, "");
    assert!(
        code.contains("crate::sync::IrqSpinLockasIrqSafeMutex")
            || code.contains("crate::sync::{IrqSpinLockasIrqSafeMutex"),
        "kernel/src/irq_safe_mutex.rs must re-export sync::IrqSpinLock as IrqSafeMutex"
    );
    assert!(!names_raw_lock(&code_of("kernel/src/irq_safe_mutex.rs")));
}

#[test]
fn mount_lock_is_a_sleep_lock() {
    let code = code_of("kernel/src/fs/breenfs/mount_lock.rs").replace(char::is_whitespace, "");
    assert!(
        code.contains("crate::sync::SleepLock") || code.contains("crate::sync::{SleepGuard,SleepLock")
            || code.contains("crate::sync::{SleepLock"),
        "BreenFS's MountLock must be built on sync::SleepLock"
    );
    assert!(
        !code.contains("held:AtomicBool"),
        "MountLock must not keep an exclusion of its own beside sync::SleepLock"
    );
}

#[test]
fn the_census_sees_each_spelling() {
    assert!(names_raw_lock(&code_only("use spin::Mutex;")));
    assert!(names_raw_lock(&code_only("static A: spin::RwLock<u8> = spin::RwLock::new(0);")));
    assert!(names_raw_lock(&code_only("use spin::{Mutex, Once};")));
    assert!(names_raw_lock(&code_only("use spin::{Once,\n    MutexGuard};")));
    assert!(names_raw_lock(&code_only("use spin::mutex::SpinMutex;")));
    assert!(!names_raw_lock(&code_only("use spin::Once;")));
    assert!(!names_raw_lock(&code_only("// spin::Mutex in prose\nlet s = \"spin::Mutex\";")));
    assert!(!names_raw_lock(&code_only("use crate::myspin::Mutex;")));
}

// --------------------------------------------------- E2.7: x86 ISR lock inventory
//
// Design §4.3: once x86 syscalls run with interrupts enabled, an x86 interrupt
// handler can land in a syscall on its own CPU. A handler that waits for a
// lock the interrupted syscall holds waits for good. So each lock an x86 ISR
// takes is an `IrqSpinLock`, whose holders mask local interrupts, and the
// inventory below pins its 8 acquisitions.
//
// Scope. ARM64 syscalls already run with interrupts enabled, so the code ARM64
// interrupts reach is already exposed to them (§4.3). The inventory is the x86
// side: the gates `interrupts.rs` installs, the IRQ 10/11 fan-out, the MSI and
// local-APIC vectors, the shootdown NMI, the timer and reschedule entry
// (`timer_entry.asm`), and the drivers and helpers each reaches by a named
// call. A file's listed functions are read, and, where `follow` is set, the
// same-file functions they call by an unqualified name, transitively. Method
// calls are not followed: a method an ISR reaches is listed by name. Each
// `crate::drivers::` call in that text must reach a listed function, and each
// interrupt gate and MSI registration must be one of the listed roots, so a
// new driver ISR cannot go unread. The scan stops at the shared kernel
// services ARM64 interrupts also call (the scheduler's wake paths, the event
// queue, softirqs, the input core and TTY, `Completion`), whose locks ARM64
// already takes with syscalls unmasked. The dispatch path that
// `check_need_resched_and_switch` reaches is checked separately: it returns
// before scheduling when it interrupts a braked syscall.
//
// Red on the tree before E2.7: virtio-sound's `SOUND_DEVICE` was a raw
// `spin::Mutex` the IRQ 10/11 handler locked, and which `sys_audio_*` took
// with interrupts enabled; virtio-blk's `engine` and `BLOCK_DEVICES`, and the
// keyboard decoder and the sound queues, were raw locks masked by hand or not
// at all.

/// A source file an x86 ISR runs, and the functions in it the ISR reaches.
struct IsrFile {
    file: &'static str,
    functions: &'static [&'static str],
    /// Also read the same-file functions these call by unqualified name.
    follow: bool,
}

const ISR_FILES: &[IsrFile] = &[
    IsrFile {
        file: "kernel/src/interrupts/timer.rs",
        functions: &["timer_interrupt_handler", "send_timer_eoi", "log_timer_frame_from_userspace", "dump_iret_frame_to_serial"],
        follow: false,
    },
    IsrFile { file: "kernel/src/interrupts/context_switch.rs", functions: &["check_need_resched_and_switch"], follow: false },
    IsrFile {
        file: "kernel/src/interrupts.rs",
        functions: &[
            "keyboard_interrupt_handler",
            "serial_interrupt_handler",
            "irq10_handler",
            "irq11_handler",
            "generic_handler",
            "apic_spurious_handler",
        ],
        follow: true,
    },
    IsrFile { file: "kernel/src/arch_impl/x86_64/irq.rs", functions: &["eoi"], follow: false },
    IsrFile { file: "kernel/src/arch_impl/x86_64/msi.rs", functions: &["dispatch"], follow: false },
    IsrFile { file: "kernel/src/arch_impl/x86_64/apic/wakeup.rs", functions: &["interrupt"], follow: true },
    IsrFile { file: "kernel/src/arch_impl/x86_64/nmi_report.rs", functions: &["unclaimed"], follow: true },
    IsrFile { file: "kernel/src/memory/tlb.rs", functions: &["shootdown_nmi_handler", "service"], follow: false },
    IsrFile { file: "kernel/src/keyboard.rs", functions: &["on_scancode"], follow: true },
    IsrFile { file: "kernel/src/serial/rx.rs", functions: &["add_serial_byte"], follow: true },
    IsrFile { file: "kernel/src/serial.rs", functions: &["transmitter_interrupt"], follow: false },
    IsrFile { file: "kernel/src/drivers/ahci/mod.rs", functions: &["handle_interrupt", "ahci_irq"], follow: true },
    IsrFile {
        file: "kernel/src/drivers/ahci/timeout_msi.rs",
        functions: &["interrupt_entry", "record_lapic_sample"],
        follow: false,
    },
    IsrFile {
        file: "kernel/src/drivers/virtio/block.rs",
        functions: &["get_device_by_index", "handle_interrupt_on_line", "handle_interrupt"],
        follow: true,
    },
    IsrFile { file: "kernel/src/drivers/nvme/mod.rs", functions: &["handle_interrupt", "drain_io_cq"], follow: true },
    IsrFile {
        file: "kernel/src/drivers/virtio/sound.rs",
        functions: &["handle_interrupt", "drain_ctrl_completion", "drain_tx_completion"],
        follow: true,
    },
    IsrFile { file: "kernel/src/drivers/e1000/mod.rs", functions: &["handle_interrupt"], follow: true },
    IsrFile { file: "kernel/src/drivers/virtio/net_legacy.rs", functions: &["handle_interrupt"], follow: true },
    IsrFile { file: "kernel/src/drivers/rtl8139.rs", functions: &["handle_interrupt"], follow: true },
    IsrFile { file: "kernel/src/drivers/xhci/mod.rs", functions: &["handle_interrupt"], follow: true },
    IsrFile { file: "kernel/src/drivers/bcm5720/mod.rs", functions: &["interrupt_slot_0", "interrupt_slot_1"], follow: true },
    IsrFile { file: "kernel/src/task/completion.rs", functions: &["complete"], follow: false },
    IsrFile { file: "kernel/src/task/deferred_work.rs", functions: &["post_deferred"], follow: true },
    IsrFile {
        file: "kernel/src/task/scheduler.rs",
        functions: &[
            "isr_unblock_for_io",
            "publish_irq_wake",
            "publish_wake",
            "wake_thread_any_context",
            "kick_cpu_x86",
            "timer_deadline_due",
            "set_resched_wanted",
            "retry_after_interrupts_x86",
        ],
        follow: false,
    },
];

/// How an ISR's lock excludes the context it interrupted on its own CPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Shape {
    /// A `sync::IrqSpinLock`: its holders mask local interrupts.
    Irq,
    /// A raw lock the ISR only try-locks, falling back as described.
    TryWithFallback(&'static str),
}

/// One lock acquisition in an inventoried ISR function.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct IsrLock {
    file: &'static str,
    function: &'static str,
    /// The receiver as written, e.g. `SOUND_DEVICE` or `self.engine`.
    receiver: &'static str,
    acquire: &'static str,
    /// The file that declares the lock.
    declared_in: &'static str,
    shape: Shape,
}

const ISR_LOCKS: &[IsrLock] = &[
    IsrLock {
        file: "kernel/src/arch_impl/x86_64/irq.rs",
        function: "eoi",
        receiver: "PICS",
        acquire: "try_lock",
        declared_in: "kernel/src/interrupts.rs",
        shape: Shape::TryWithFallback("writes the 8259 EOI ports directly"),
    },
    IsrLock {
        file: "kernel/src/keyboard.rs",
        function: "on_scancode",
        receiver: "DECODER",
        acquire: "try_lock",
        declared_in: "kernel/src/keyboard.rs",
        shape: Shape::Irq,
    },
    IsrLock {
        file: "kernel/src/drivers/ahci/mod.rs",
        function: "handle_interrupt",
        receiver: "PORT_POLL[port]",
        acquire: "try_lock",
        declared_in: "kernel/src/drivers/ahci/mod.rs",
        shape: Shape::Irq,
    },
    IsrLock {
        file: "kernel/src/drivers/virtio/block.rs",
        function: "handle_interrupt",
        receiver: "self.engine",
        acquire: "lock",
        declared_in: "kernel/src/drivers/virtio/block.rs",
        shape: Shape::Irq,
    },
    IsrLock {
        file: "kernel/src/drivers/virtio/block.rs",
        function: "with_block_devices",
        receiver: "BLOCK_DEVICES",
        acquire: "lock",
        declared_in: "kernel/src/drivers/virtio/block.rs",
        shape: Shape::Irq,
    },
    IsrLock {
        file: "kernel/src/drivers/virtio/sound.rs",
        function: "get_device",
        receiver: "SOUND_DEVICE",
        acquire: "lock",
        declared_in: "kernel/src/drivers/virtio/sound.rs",
        shape: Shape::Irq,
    },
    IsrLock {
        file: "kernel/src/drivers/virtio/sound.rs",
        function: "drain_ctrl_completion",
        receiver: "self.ctrl_queue",
        acquire: "try_lock",
        declared_in: "kernel/src/drivers/virtio/sound.rs",
        shape: Shape::Irq,
    },
    IsrLock {
        file: "kernel/src/drivers/virtio/sound.rs",
        function: "drain_tx_completion",
        receiver: "self.tx_queue",
        acquire: "try_lock",
        declared_in: "kernel/src/drivers/virtio/sound.rs",
        shape: Shape::Irq,
    },
];

/// Gates `interrupts.rs` installs that are synchronous exceptions, not
/// interrupts: each runs at the instruction that raised it, in the context
/// that instruction ran in, so whether that context had interrupts enabled
/// does not change what it holds when the handler runs.
const EXCEPTION_GATES: &[&str] = &[
    "alignment_check_handler",
    "debug_handler",
    "divide_by_zero_handler",
    "double_fault_handler",
    "general_protection_fault_handler",
    "invalid_opcode_handler",
    "page_fault_handler",
    "simd_floating_point_handler",
    "stack_segment_fault_handler",
    "x87_floating_point_handler",
];

/// Interrupt gates installed with `set_handler_fn`: the listed roots, the MSI
/// table (`*entry`, `msi::dispatch`) and the shootdown NMI.
const INTERRUPT_GATES: &[&str] = &[
    "*entry",
    "apic_spurious_handler",
    "crate::memory::tlb::shootdown_nmi_handler",
    "generic_handler",
    "irq10_handler",
    "irq11_handler",
    "keyboard_interrupt_handler",
    "serial_interrupt_handler",
];

/// The 5 MSI vector registrations: (file, arguments with whitespace removed).
/// The handler named in each is a listed root (xHCI passes its own
/// `handle_interrupt` through `platform::enable_interrupt`, and BCM5720's
/// `HANDLERS` holds `interrupt_slot_0` and `interrupt_slot_1`).
const MSI_REGISTRATIONS: &[(&str, &str)] = &[
    ("kernel/src/arch_impl/x86_64/apic/wakeup.rs", "interrupt"),
    ("kernel/src/drivers/ahci/mod.rs", "pci_dev,timeout_msi::interrupt_entry"),
    ("kernel/src/drivers/bcm5720/mod.rs", "&f.device,HANDLERS[slot]"),
    ("kernel/src/drivers/e1000/mod.rs", "&device,handle_interrupt"),
    ("kernel/src/drivers/xhci/platform.rs", "device,handler"),
];

/// `crate::drivers::` paths that name a function re-exported from a child.
const DRIVER_REEXPORTS: &[(&str, &str, &str)] =
    &[("crate::drivers::ahci::record_lapic_sample", "kernel/src/drivers/ahci/timeout_msi.rs", "record_lapic_sample")];

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// The bodies of the functions named `name` in `code`, methods and free
/// functions alike.
fn fn_bodies<'a>(code: &'a str, name: &str) -> Vec<&'a str> {
    let bytes = code.as_bytes();
    let needle = format!("fn {name}");
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(off) = code[from..].find(&needle) {
        let at = from + off;
        from = at + needle.len();
        if (at > 0 && is_ident(bytes[at - 1])) || bytes.get(from).is_some_and(|&b| is_ident(b)) {
            continue;
        }
        let Some(stop) = code[from..].find(|c| c == '{' || c == ';').map(|n| from + n) else {
            continue;
        };
        if let Some(body) = braced_body(&code[stop..]) {
            out.push(body);
        }
    }
    out
}

fn braced_body(code: &str) -> Option<&str> {
    let rest = code.strip_prefix('{')?;
    let mut depth = 1;
    for (at, byte) in rest.bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&code[..at + 2]);
                }
            }
            _ => {}
        }
    }
    None
}

/// Identifiers called by an unqualified name in `body`: `name(`, not
/// `x.name(` or `path::name(`.
fn unqualified_calls(body: &str) -> BTreeSet<String> {
    let bytes = body.as_bytes();
    let mut out = BTreeSet::new();
    let mut i = 0;
    while i < bytes.len() {
        if is_ident(bytes[i]) && (i == 0 || !is_ident(bytes[i - 1])) {
            let start = i;
            while i < bytes.len() && is_ident(bytes[i]) {
                i += 1;
            }
            let mut j = i;
            while j < bytes.len() && bytes[j] == b' ' {
                j += 1;
            }
            let before = body[..start].trim_end().as_bytes().last().copied();
            if bytes.get(j) == Some(&b'(') && !matches!(before, Some(b'.') | Some(b':')) {
                out.insert(body[start..i].to_string());
            }
        } else {
            i += 1;
        }
    }
    out
}

/// The inventoried functions of `entry`: its list, and with `follow` the
/// same-file functions they call, transitively.
fn isr_functions(code: &str, entry: &IsrFile) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    let mut todo: Vec<String> = entry.functions.iter().map(|s| s.to_string()).collect();
    while let Some(name) = todo.pop() {
        if seen.contains(&name) {
            continue;
        }
        let bodies = fn_bodies(code, &name);
        if bodies.is_empty() {
            if entry.functions.contains(&name.as_str()) {
                panic!("{}: no fn {name}", entry.file);
            }
            continue;
        }
        seen.insert(name);
        if entry.follow {
            for body in bodies {
                todo.extend(unqualified_calls(body).into_iter().filter(|c| !seen.contains(c)));
            }
        }
    }
    seen
}

/// `receiver.lock()` and `receiver.try_lock()` in `body`.
fn lock_calls(body: &str) -> Vec<(String, &'static str)> {
    let mut out = Vec::new();
    for acquire in ["lock", "try_lock"] {
        let needle = format!(".{acquire}()");
        for (at, _) in body.match_indices(&needle) {
            let bytes = body.as_bytes();
            let mut start = at;
            while start > 0 && (is_ident(bytes[start - 1]) || matches!(bytes[start - 1], b'.' | b'[' | b']')) {
                start -= 1;
            }
            out.push((body[start..at].to_string(), acquire));
        }
    }
    out
}

/// The inventory the source has: each acquisition in each inventoried function.
fn isr_lock_census(read: &dyn Fn(&str) -> String) -> BTreeSet<(String, String, String, String)> {
    let mut found = BTreeSet::new();
    for entry in ISR_FILES {
        let code = read(entry.file);
        for function in isr_functions(&code, entry) {
            for body in fn_bodies(&code, &function) {
                for (receiver, acquire) in lock_calls(body) {
                    found.insert((entry.file.to_string(), function.clone(), receiver, acquire.to_string()));
                }
            }
        }
    }
    found
}

/// The declared type of `receiver` (a static, or a struct field for
/// `self.field`; an index is dropped), whitespace removed.
fn declared_type(code: &str, receiver: &str) -> Option<String> {
    let name = receiver.trim_start_matches("self.");
    let name = name.split('[').next().unwrap();
    for line in code.lines() {
        let line = line.trim_start();
        let rest = ["pub static ", "static ", "pub(crate) static ", "pub(super) static "]
            .iter()
            .find_map(|p| line.strip_prefix(p))
            .and_then(|r| r.strip_prefix(name))
            .and_then(|r| r.trim_start().strip_prefix(':'));
        let field = ["", "pub ", "pub(crate) ", "pub(super) "]
            .iter()
            .find_map(|p| line.strip_prefix(p))
            .and_then(|r| r.strip_prefix(name))
            .and_then(|r| r.strip_prefix(':'));
        if let Some(ty) = rest.or(field) {
            let ty = ty.split('=').next().unwrap().trim().trim_end_matches(',');
            return Some(ty.replace(char::is_whitespace, ""));
        }
    }
    None
}

fn is_irq_spin_lock(ty: &str) -> bool {
    let ty = ty.trim_start_matches('[');
    let ty = ["crate::sync::", "crate::irq_safe_mutex::", "sync::"].iter().fold(ty, |t, p| t.strip_prefix(p).unwrap_or(t));
    ty.starts_with("IrqSpinLock<") || ty.starts_with("IrqSafeMutex<")
}

/// Each listed lock's declaration matches its shape, and a blocking
/// acquisition is of an `IrqSpinLock`.
fn isr_lock_type_failures(read: &dyn Fn(&str) -> String) -> Vec<String> {
    let mut failures = Vec::new();
    for lock in ISR_LOCKS {
        let code = read(lock.declared_in);
        let Some(ty) = declared_type(&code, lock.receiver) else {
            failures.push(format!("{}: no declaration of {}", lock.declared_in, lock.receiver));
            continue;
        };
        let irq = is_irq_spin_lock(&ty);
        if lock.shape == Shape::Irq && !irq {
            failures.push(format!(
                "{} {}: {} is `{ty}`; an x86 ISR's lock must be a sync::IrqSpinLock",
                lock.file, lock.function, lock.receiver
            ));
        }
        if lock.acquire == "lock" && lock.shape != Shape::Irq {
            failures.push(format!("{} {}: a blocking acquisition in an ISR must be of an IrqSpinLock", lock.file, lock.function));
        }
    }
    failures
}

fn read_repo(rel: &str) -> String {
    code_of(rel)
}

#[test]
fn x86_isr_locks_are_the_inventory() {
    let found = isr_lock_census(&read_repo);
    let listed: BTreeSet<_> = ISR_LOCKS
        .iter()
        .map(|l| (l.file.to_string(), l.function.to_string(), l.receiver.to_string(), l.acquire.to_string()))
        .collect();
    let new: Vec<_> = found.difference(&listed).collect();
    let stale: Vec<_> = listed.difference(&found).collect();
    assert!(new.is_empty(), "x86 ISR lock acquisitions missing from ISR_LOCKS: {new:#?}");
    assert!(stale.is_empty(), "ISR_LOCKS rows with no acquisition left in the source: {stale:#?}");
}

#[test]
fn x86_isr_locks_are_irq_spin_locks() {
    let failures = isr_lock_type_failures(&read_repo);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn the_isr_lock_type_rule_is_not_vacuous() {
    let sound = "kernel/src/drivers/virtio/sound.rs";
    let mutant = |rel: &str| {
        let code = read_repo(rel);
        if rel != sound {
            return code;
        }
        let at = code.find("static SOUND_DEVICE:").expect("SOUND_DEVICE");
        let end = at + code[at..].find('=').unwrap();
        format!("{}static SOUND_DEVICE: Mutex<Option<Arc<VirtioSoundDevice>>> {}", &code[..at], &code[end..])
    };
    assert!(isr_lock_type_failures(&mutant).iter().any(|f| f.contains("SOUND_DEVICE")));
    let added = |rel: &str| {
        let code = read_repo(rel);
        if rel != "kernel/src/drivers/e1000/mod.rs" {
            return code;
        }
        code.replacen("fn handle_interrupt() {", "fn handle_interrupt() { let _g = STATE.lock();", 1)
    };
    let found = isr_lock_census(&added);
    assert!(found.iter().any(|(f, _, r, _)| f.ends_with("e1000/mod.rs") && r == "STATE"));
}

#[test]
fn x86_interrupt_gates_and_vectors_are_inventoried() {
    let idt = read_repo("kernel/src/interrupts.rs");
    let mut gates = BTreeSet::new();
    for (at, _) in idt.match_indices("set_handler_fn(") {
        let rest = &idt[at + "set_handler_fn(".len()..];
        gates.insert(rest[..rest.find(')').unwrap()].trim().to_string());
    }
    let expected: BTreeSet<String> =
        EXCEPTION_GATES.iter().chain(INTERRUPT_GATES).map(|s| s.to_string()).collect();
    assert_eq!(gates, expected, "interrupts.rs installs a gate the ISR inventory does not classify");

    let mut root = PathBuf::new();
    root.push(repo_root());
    let mut files = Vec::new();
    rust_files(&root.join("kernel/src"), &mut files);
    let mut registrations = BTreeSet::new();
    for path in files {
        let rel = path.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
        let code = code_of(&rel);
        for needle in ["msi::enable(", "msi::reserve("] {
            for (at, _) in code.match_indices(needle) {
                let rest = &code[at + needle.len()..];
                let mut depth = 1usize;
                let end = rest
                    .char_indices()
                    .find(|&(_, c)| {
                        depth = match c {
                            '(' => depth + 1,
                            ')' => depth - 1,
                            _ => depth,
                        };
                        depth == 0
                    })
                    .unwrap()
                    .0;
                registrations.insert((rel.clone(), rest[..end].replace(char::is_whitespace, "")));
            }
        }
    }
    let expected: BTreeSet<(String, String)> =
        MSI_REGISTRATIONS.iter().map(|(f, a)| (f.to_string(), a.to_string())).collect();
    assert_eq!(registrations, expected, "an MSI vector registration the ISR inventory does not list");
    let xhci = read_repo("kernel/src/drivers/xhci/mod.rs").replace(char::is_whitespace, "");
    assert!(xhci.contains("platform::enable_interrupt(&self.pci,handle_interrupt)"));
    let bcm = read_repo("kernel/src/drivers/bcm5720/mod.rs").replace(char::is_whitespace, "");
    assert!(bcm.contains("=[interrupt_slot_0,interrupt_slot_1];"));

    // Each driver an inventoried function calls by path is inventoried too.
    let mut missing = Vec::new();
    for entry in ISR_FILES {
        let code = read_repo(entry.file);
        for function in isr_functions(&code, entry) {
            for body in fn_bodies(&code, &function) {
                for (at, _) in body.match_indices("crate::drivers::") {
                    let path: String = body[at..]
                        .chars()
                        .take_while(|&c| c.is_ascii_alphanumeric() || c == '_' || c == ':')
                        .collect();
                    if !body[at + path.len()..].trim_start().starts_with('(') {
                        continue;
                    }
                    let (file, name) = match DRIVER_REEXPORTS.iter().find(|(p, _, _)| *p == path) {
                        Some(&(_, file, name)) => (file.to_string(), name.to_string()),
                        None => {
                            let segments: Vec<&str> = path.trim_start_matches("crate::").split("::").collect();
                            let (name, module) = segments.split_last().unwrap();
                            let base = format!("kernel/src/{}", module.join("/"));
                            let file = if repo_root().join(format!("{base}.rs")).exists() {
                                format!("{base}.rs")
                            } else {
                                format!("{base}/mod.rs")
                            };
                            (file, name.to_string())
                        }
                    };
                    let listed = ISR_FILES.iter().find(|e| e.file == file).is_some_and(|e| {
                        isr_functions(&read_repo(e.file), e).contains(&name)
                    });
                    if !listed {
                        missing.push(format!("{} {function}: {path} ({file})", entry.file));
                    }
                }
            }
        }
    }
    assert!(missing.is_empty(), "ISR calls into drivers the inventory does not read:\n{}", missing.join("\n"));
}

/// An interrupt that lands in a braked x86 syscall returns from
/// `check_need_resched_and_switch` before it makes a scheduling decision, so
/// it takes 0 of the dispatch path's locks.
#[test]
fn an_interrupt_in_a_braked_syscall_does_not_dispatch() {
    let code = read_repo("kernel/src/interrupts/context_switch.rs");
    let bodies = fn_bodies(&code, "check_need_resched_and_switch");
    let body = bodies.first().expect("check_need_resched_and_switch");
    let gate = body.find("if switch_barred(from_userspace) {").expect("the depth gate");
    let returns = body[gate..].find("return;").map(|n| gate + n).unwrap();
    let decision = body.find("take_resched_wanted()").expect("the scheduling decision");
    assert!(
        returns < decision && body[gate..returns].matches('{').count() == 1,
        "the depth gate must return before the scheduling decision"
    );
    let bodies = fn_bodies(&code, "switch_barred");
    let barred = bodies.first().expect("switch_barred");
    assert!(barred.contains("!from_userspace && count != 0"), "a kernel return with a hold must be barred");
}
