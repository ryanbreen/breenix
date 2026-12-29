use super::{
    small_files_mount, write_at, BreenFs, FileSystem, InodeAttrs, NewNode, NodeKind, YieldWait,
    FILES_PER_SHARD, PAYLOAD, ROOT_DIR, SHARDS,
};
use crate::{
    btree::measurement,
    counted_mutex,
    fs::vfs::{
        path_cache::{self, OpenCache},
        NodeAttrs,
    },
    preempt::context::{self, Event},
};
use std::{cell::Cell, process::Command, rc::Rc};

const MOUNT_ID: usize = 3_477_003;
const FILES: usize = SHARDS * FILES_PER_SHARD;
const METRICS: [&str; 7] = [
    "node decodes",
    "leaf-occupancy computations",
    "decoded-node cache lookups",
    "decoded-node cache misses",
    "path-cache hits",
    "path-cache misses",
    "lock acquisitions",
];
// The same replay, with its one-sync-per-shard create schedule, and counters
// run on detached origin/main 46cd12aa7 and again on 8a37ff223, which gave
// the same totals. The old decoder has no payload accumulation to instrument.
const MAIN_TOTAL: [u64; 7] = [296, 0, 2_255, 592, 30_418, 422, 92_731];

/// Run the body of the test `name` in a process of its own.
///
/// Path-cache sets, topology, and instance IDs are process-wide. Other tests'
/// mounts and releases would change the collision pattern, drop a resident
/// snapshot, or invalidate a walk.
fn alone(name: &str, body: fn()) {
    const CHILD: &str = "BREENFS_SMALL_FILES_STAT_CHILD";
    if std::env::var_os(CHILD).is_some() {
        body();
        return;
    }

    let test = module_path!().split_once("::").unwrap().1.to_owned() + "::" + name;
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test, "--nocapture"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    print!("{stdout}");
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed"),
        "{name} exited {}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
fn small_files_stat_work_does_not_exceed_main() {
    alone("small_files_stat_work_does_not_exceed_main", replay);
}

fn replay() {
    let (fs, _disk) = small_files_mount(MOUNT_ID);
    let directory = || NewNode::Directory {
        attrs: InodeAttrs::new(0o755, 0, 0),
    };
    let base = fs.create(ROOT_DIR, b"small-files", directory()).unwrap();
    let shards: Vec<_> = (0..SHARDS).map(|shard| format!("{shard:04x}")).collect();
    let names: Vec<_> = (0..FILES_PER_SHARD)
        .map(|entry| format!("artifact-{entry:04x}.o"))
        .collect();
    // io_work::make_paths creates every shard before the first file.
    for shard in &shards {
        fs.create(base, shard.as_bytes(), directory()).unwrap();
    }

    for (shard_index, shard) in shards.iter().enumerate() {
        for name in &names {
            let components = [b"small-files".as_slice(), shard.as_bytes(), name.as_bytes()];
            let (parents, leaf) = components.split_at(components.len() - 1);
            let parent = open_parent(fs.as_ref(), parents);
            assert!(path_cache::lookup_open(&parent, leaf[0]).unwrap().is_none());
            let mut opened = None;
            fs.create_open(
                parent.ino,
                leaf[0],
                NodeKind::Regular,
                &|_| Ok(InodeAttrs::new(0o644, 0, 0)),
                &mut |node| {
                    opened = Some(node);
                    Ok(())
                },
            )
            .unwrap();
            write_at(&fs, &opened.unwrap(), 0, &PAYLOAD);
        }
        // A fixed publication schedule: one sync per shard, so how creates
        // batch under admission pressure cannot move the stat measurement
        // (DEV-270(2)). The last shard stays live when the first stat starts.
        if shard_index + 1 < SHARDS {
            fs.sync().unwrap();
        }
    }

    let mount_locks = Rc::new(Cell::new(0));
    let observed = mount_locks.clone();
    context::observer(Some(Box::new(move |event| {
        if matches!(event, Event::Acquire(_)) {
            observed.set(observed.get() + 1);
        }
    })));
    measurement::take_decodes();
    measurement::take_leaf_occupancies();
    measurement::take_node_cache();
    counted_mutex::start_counting();
    let (mut hits, mut misses, _, _) = path_cache::counters();
    let mut total = [0; METRICS.len()];
    for shard in &shards {
        for name in &names {
            let parents = [b"small-files".as_slice(), shard.as_bytes()];
            let name = name.as_bytes();
            let attrs = cached_stat(fs.as_ref(), &parents, name).unwrap_or_else(|| {
                let parent = open_parent(fs.as_ref(), &parents);
                path_cache::lookup_terminal(&parent, name, true)
                    .unwrap()
                    .unwrap()
                    .1
            });
            assert_eq!(attrs.size, PAYLOAD.len() as u64);
            let (new_hits, new_misses, _, _) = path_cache::counters();
            let [node_lookups, node_misses] = measurement::take_node_cache();
            let work = [
                measurement::take_decodes(),
                measurement::take_leaf_occupancies(),
                node_lookups,
                node_misses,
                new_hits - hits,
                new_misses - misses,
                counted_mutex::take_acquisitions() + mount_locks.replace(0),
            ];
            (hits, misses) = (new_hits, new_misses);
            for (total, count) in total.iter_mut().zip(work) {
                *total += count;
            }
        }
    }
    counted_mutex::stop_counting();
    context::observer(None);

    println!("small-files stat totals ({FILES} stats): {total:?}");
    let increased: Vec<_> = METRICS
        .into_iter()
        .zip(MAIN_TOTAL)
        .zip(total)
        .filter(|&((_, main), head)| head > main)
        .collect();
    assert!(
        increased.is_empty(),
        "stat work increased ((metric, main), head): {increased:?}"
    );
}

// The cache calls made by namei for an absolute, in-mount path with only
// searchable directories and a regular-file terminal component.
fn cached_stat(fs: &BreenFs<YieldWait>, parents: &[&[u8]], name: &[u8]) -> Option<NodeAttrs> {
    let mut parent = path_cache::cached_anchor(fs, ROOT_DIR)?;
    path_cache::cached_attrs(&parent)?;
    let mut room = core::mem::MaybeUninit::uninit();
    for component in parents {
        parent = path_cache::cached_step(&parent, component, false, &mut room)?.0?;
    }
    path_cache::cached_step(&parent, name, true, &mut room).map(|(_, attrs)| *attrs)
}

fn open_parent(fs: &BreenFs<YieldWait>, components: &[&[u8]]) -> std::sync::Arc<crate::vfs::VNode> {
    let (mut parent, attrs) =
        path_cache::open_anchor(fs, ROOT_DIR, OpenCache::Fill).unwrap();
    assert_eq!(attrs.kind, NodeKind::Directory);
    for component in components {
        let (node, attrs) = path_cache::lookup_open(&parent, component)
            .unwrap()
            .unwrap();
        assert_eq!(attrs.kind, NodeKind::Directory);
        parent = node;
    }
    parent
}

#[test]
fn namespace_edits_keep_parent_attr_lookup_off_the_mount_lock() {
    alone("namespace_edits_keep_parent_attr_lookup_off_the_mount_lock", namespace_edits);
}

fn namespace_edits() {
    let (fs, _disk) = small_files_mount(3_481_203);
    let dir = fs.create(ROOT_DIR, b"shard", NewNode::Directory {
        attrs: InodeAttrs::new(0o755, 0, 0),
    }).unwrap();
    let parent = fs.open(dir).unwrap();
    let before = fs.getattr(dir).unwrap(); // Warm the resident parent snapshot.

    let acquisitions = Rc::new(Cell::new(0));
    let measure = |run: &mut dyn FnMut()| {
        let count = acquisitions.clone();
        context::observer(Some(Box::new(move |event| {
            if matches!(event, Event::Acquire(_)) {
                count.set(count.get() + 1);
            }
        })));
        run();
        context::observer(None);
        acquisitions.replace(0)
    };
    let mut after_create = None;
    let create = crate::time::with_unix_time(2, || measure(&mut || {
        assert!(path_cache::lookup_open(&parent, b"file").unwrap().is_none());
        fs.create_open(
            dir, b"file", NodeKind::Regular, &|_| Ok(InodeAttrs::new(0o644, 0, 0)),
            &mut |_| Ok(()),
        ).unwrap();
        after_create = Some(fs.getattr(dir).unwrap());
    }));
    assert_eq!(after_create, Some(fs.read_attrs(dir).unwrap()));
    assert_ne!(after_create.unwrap().times.mtime, before.times.mtime);

    let mut after_unlink = None;
    let unlink = crate::time::with_unix_time(3, || measure(&mut || {
        fs.unlink_file(dir, b"file", &|_, _| Ok(())).unwrap().unwrap();
        after_unlink = Some(fs.getattr_for_directory_open(dir).unwrap());
    }));
    assert_eq!(after_unlink, Some(fs.read_attrs(dir).unwrap()));
    assert_ne!(after_unlink.unwrap().times.mtime, after_create.unwrap().times.mtime);

    // The descriptor callback can overlap a deferred touch on the pinned
    // parent. It must leave the next reader to apply that stamp.
    crate::time::with_unix_time(4, || {
        fs.create_open(
            dir, b"touched", NodeKind::Regular, &|_| Ok(InodeAttrs::new(0o644, 0, 0)),
            &mut |_| {
                fs.touch(&parent, true);
                Ok(())
            },
        ).unwrap();
    });
    assert!(path_cache::cached_attrs(&parent).is_none(), "pending parent touch");
    assert_eq!(fs.getattr(dir).unwrap().times.atime.sec, 4);
    assert_eq!([create, unlink], [2, 1], "absent-name pass and create, then terminal unlink");
}
