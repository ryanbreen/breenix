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
            names_raw_lock(&code).then_some(rel)
        })
        .collect()
}

/// The files that still use raw spin locks at E2.6a, by path under
/// `kernel/src/`. E2.6b onward removes entries as each subsystem migrates.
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
    "drivers/ahci/mod.rs",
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
    "drivers/virtio/sound.rs",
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
    "keyboard.rs",
    "logger.rs",
    "main_aarch64.rs",
    "memory/file_map.rs",
    "memory/frame_allocator.rs",
    "memory/heap.rs",
    "memory/kernel_stack.rs",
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
