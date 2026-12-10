//! Exact counters: the engine's device and lock counts, the path cache's,
//! the B-tree's and the VFS adapter's host measurements, and the kernel's
//! own mutation-cost report (the text the profile's fs-before/after files
//! hold), as running totals a snapshot copies.
use super::{engine, world::World};
use crate::fs::vfs::FileSystem;
use std::sync::Mutex;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub values: BTreeMap<String, u64>,
}

/// Running totals of both host threads' counters (the overlapped worker
/// drains its thread-local counters here after each job).
static TOTALS: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());

fn add(name: &str, amount: u64) {
    *TOTALS.lock().unwrap().entry(name.to_string()).or_default() += amount;
}

/// Move this thread's thread-local filesystem counters into the totals.
pub fn drain_thread() {
    use crate::btree::measurement as tree;
        let [reservations, granted, retained, returned, inode_writes, node_writes, node_reads, refreshes] =
            tree::take_mutations();
        for (name, value) in [
            ("tree.reservations", reservations),
            ("tree.blocks_granted", granted),
            ("tree.blocks_retained", retained),
            ("tree.blocks_returned", returned),
            ("tree.inode_writes", inode_writes),
            ("tree.node_writes", node_writes),
            ("tree.node_reads", node_reads),
            ("tree.vnode_refreshes", refreshes),
        ] {
            add(name, value);
        }
        let [decodes, items, fs_walks, space_walks] = tree::take_work();
        add("tree.node_decodes", decodes);
        add("tree.items_visited", items);
        add("tree.fs_reservation_walks", fs_walks);
        add("tree.space_reservation_walks", space_walks);
        let [lookups, misses] = tree::take_node_cache();
        add("tree.node_cache_lookups", lookups);
        add("tree.node_cache_misses", misses);
        let [reservation, dirty, publications] = crate::breenfs::vfs::measurement::take_work();
        add("commit.reservation_pressure", reservation);
        add("commit.dirty_pressure", dirty);
        add("commit.publications_counted", publications);
}

impl Snapshot {
    pub fn take(world: &World) -> Self {
        drain_thread();
        // The foreground's own spin acquisitions (the worker thread does
        // not count them).
        add("locks.spin_acquisitions", crate::counted_mutex::take_acquisitions());

        let mut values = TOTALS.lock().unwrap().clone();
        let (hits, misses, invalidations, views) = crate::fs::vfs::path_cache::counters();
        values.insert("path_cache.hits".into(), hits);
        values.insert("path_cache.misses".into(), misses);
        values.insert("path_cache.invalidations".into(), invalidations);
        values.insert("path_cache.view_invalidations".into(), views);
        let [name, attrs, replace, touch] = crate::fs::vfs::path_cache::invalidation_sites();
        values.insert("path_invalidations.name".into(), name);
        values.insert("path_invalidations.attrs".into(), attrs);
        values.insert("path_invalidations.replace".into(), replace);
        values.insert("path_invalidations.touch".into(), touch);
        let c = engine::with(|engine| engine.c.clone());
        for (name, value) in [
            ("device.write_calls", c.write_calls),
            ("device.write_bytes", c.write_bytes),
            ("device.write_chains", c.write_chains),
            ("engine.checkpoint_data_runs", c.checkpoint_data_runs),
            ("device.read_calls", c.read_calls),
            ("device.read_bytes", c.read_bytes),
            ("device.flushes", c.flushes),
            ("locks.fg_mount_attempts", c.fg_lock_attempts),
            ("locks.fg_mount_waits", c.fg_lock_waits),
            ("locks.fg_mount_wait_ns", c.fg_lock_wait_ns),
            ("locks.fg_mount_long_waits", c.fg_lock_long_waits),
            ("locks.fg_mount_long_wait_ns", c.fg_lock_long_wait_ns),
            ("locks.worker_holds", c.worker_holds),
            ("locks.worker_hold_ns", c.worker_hold_ns),
            ("locks.fg_holds", c.fg_holds),
            ("locks.fg_hold_ns", c.fg_hold_ns),
            ("worker.passes", c.worker_passes),
            ("worker.inline_passes", c.inline_passes),
            ("worker.inline_publications", c.inline_publications),
            ("commit.publications", c.publications),
            ("engine.observer_events", c.observer_events),
            ("engine.device_wait_fg_ns", c.device_wait_fg_ns),
            ("engine.device_wait_wk_ns", c.device_wait_wk_ns),
            ("engine.modeled_ns", c.modeled_ns),
        ] {
            values.insert(name.into(), value);
        }
        for (label, (n, ns)) in &c.holds_by_phase {
            values.insert(format!("holds.{label}.n"), *n);
            values.insert(format!("holds.{label}.ns"), *ns);
        }
        {
            use crate::breenfs::front::counters::{JOURNAL_N, JOURNAL_NS};
            use std::sync::atomic::Ordering::Relaxed;
            for (i, kind) in ["create", "inode", "remove", "other"].iter().enumerate() {
                values.insert(format!("journal.{kind}.n"), JOURNAL_N[i].load(Relaxed));
                values.insert(format!("journal.{kind}.ns"), JOURNAL_NS[i].load(Relaxed));
            }
            use crate::breenfs::front::counters as front;
            for (name, counter) in [
                ("front.frozen_lists", &front::FROZEN_LISTS),
                ("front.checkpoint_lists", &front::CHECKPOINT_LISTS),
                ("front.frozen_early", &front::FROZEN_EARLY),
                ("front.frozen_landing", &front::FROZEN_LANDING),
                ("front.landing_waits", &front::LANDING_WAITS),
                ("front.unlinks", &front::UNLINKS),
                ("front.rmdirs", &front::RMDIRS),
                ("front.materialized", &front::MATERIALIZED),
                ("front.materialized_changes", &front::MATERIALIZED_CHANGES),
                ("front.applied_changes", &front::APPLIED_CHANGES),
            ] {
                values.insert(name.into(), counter.load(Relaxed));
            }
            for (i, decline) in front::DECLINES.iter().enumerate() {
                values.insert(format!("front.decline.{i}"), decline.load(Relaxed));
            }
        }
        values.insert("syscalls".into(), world.syscalls);
        let [charged, grants_next, free, reserve] = crate::breenfs::vfs::measurement::ledger(&world.fs);
        values.insert("ledger.charged".into(), charged);
        values.insert("ledger.grants_next".into(), grants_next);
        values.insert("ledger.free".into(), free);
        values.insert("ledger.reserve".into(), reserve);
        // The kernel's mutation-cost report: completed spans and their time.
        let mut text = String::new();
        let _ = world.fs.mutation_costs("sim", &mut text);
        if let Some(dir) = std::env::var_os("BREENFS_SIM_DUMP") {
            static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let (hits, misses, invalidations, views) = crate::fs::vfs::path_cache::counters();
            let head = format!("path_cache hits={hits} misses={misses} invalidations={invalidations} view_invalidations={views}\n");
            let _ = std::fs::write(std::path::Path::new(&dir).join(format!("snapshot-{n:03}.txt")), head + &text);
        }
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("mutation_cost ") {
                let field = |key: &str| {
                    rest.split_whitespace()
                        .find_map(|kv| kv.strip_prefix(key))
                        .and_then(|value| value.parse::<u64>().ok())
                };
                let op = rest.split_whitespace().find_map(|kv| kv.strip_prefix("op=")).unwrap_or("?");
                let phase = rest.split_whitespace().find_map(|kv| kv.strip_prefix("phase=")).unwrap_or("?");
                if let (Some(completed), Some(total)) = (field("completed="), field("total_ns=")) {
                    values.insert(format!("span.{op}.{phase}.n"), completed);
                    values.insert(format!("span.{op}.{phase}.ns"), total);
                }
            } else if let Some(at) = line.find("write_bytes=") {
                if let Ok(bytes) = line[at + 12..].trim().parse::<u64>() {
                    values.insert("fs.write_bytes".into(), bytes);
                }
            }
        }
        Snapshot { values }
    }

    pub fn delta(&self, before: &Snapshot) -> BTreeMap<String, u64> {
        self.values
            .iter()
            .map(|(name, &after)| (name.clone(), after.saturating_sub(before.values.get(name).copied().unwrap_or(0))))
            .collect()
    }
}

/// One syscall of kind `label` took `ns` of foreground virtual time (entry
/// to exit, the modeled constants included). Each call is also counted
/// under the checkpoint phase at its start (`sys.<label>.p0` no checkpoint, `.p1`
/// frozen, `.p2` installed with its replay or refresh pending; design 6.1),
/// so a piece reads with and without a checkpoint beside it, and as
/// `sys.<label>.ho` when the worker's host thread ran since the previous
/// syscall ended or during this one: that host time follows the host's
/// cache state, not the kernel's work.
///
/// The bookkeeping runs off the clock: a part's record is made inside the
/// syscall that contains it, and its string keys and map inserts are host
/// work the kernel does not do (it had added about 0.9 us to each open).
pub fn add_syscall(label: &str, ns: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    engine::untimed(|| {
        add(&format!("sys.{label}.n"), 1);
        add(&format!("sys.{label}.ns"), ns);
        let phase = PHASE_AT.load(Relaxed);
        add(&format!("sys.{label}.p{phase}.n"), 1);
        add(&format!("sys.{label}.p{phase}.ns"), ns);
        if HANDOFFS_SEEN.load(Relaxed) != engine::overlap::handoffs() || HANDED.load(Relaxed) {
            add(&format!("sys.{label}.ho.n"), 1);
            add(&format!("sys.{label}.ho.ns"), ns);
        }
    });
}

static PHASE_AT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static HANDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static HANDOFFS_SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A syscall starts: note the checkpoint phase and whether the worker's
/// thread ran since the previous syscall ended.
pub fn syscall_start() {
    use std::sync::atomic::Ordering::Relaxed;
    PHASE_AT.store(crate::breenfs::vfs::measurement::checkpoint_phase(), Relaxed);
    let now = engine::overlap::handoffs();
    HANDED.store(now != HANDOFFS_SEEN.load(Relaxed), Relaxed);
    HANDOFFS_SEEN.store(now, Relaxed);
}

/// The syscall ended: later handoffs belong to the next one.
pub fn settle_handoffs() {
    use std::sync::atomic::Ordering::Relaxed;
    HANDOFFS_SEEN.store(engine::overlap::handoffs(), Relaxed);
}

/// Spin-lock acquisitions a workload took out of the counter itself.
pub fn add_locks(count: u64) {
    add("locks.spin_acquisitions", count);
}

/// Start counting spin-mutex acquisitions on this thread.
pub fn start() {
    crate::counted_mutex::start_counting();
}
