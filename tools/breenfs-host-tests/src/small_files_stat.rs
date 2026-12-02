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
// The same replay and counters grafted onto detached origin/main 0c371a51c.
// The old decoder has no payload accumulation to instrument.
const MAIN_TOTAL: [u64; 7] = [292, 0, 2_332, 584, 30_504, 422, 93_872];

#[test]
fn small_files_stat_work_does_not_exceed_main() {
    const CHILD: &str = "BREENFS_SMALL_FILES_STAT_CHILD";
    if std::env::var_os(CHILD).is_some() {
        replay();
        return;
    }

    // Path-cache sets, topology and instance IDs are process-wide. Other
    // mounts would change the collision pattern or invalidate this walk.
    let test = module_path!().split_once("::").unwrap().1.to_owned()
        + "::small_files_stat_work_does_not_exceed_main";
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test, "--nocapture"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    print!("{stdout}");
    assert!(
        output.status.success() && stdout.contains("small-files stat totals"),
        "replay exited {}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );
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
        // Give the production worker a fixed clock during creates, leaving
        // the last shard live when the first stat starts.
        if (shard_index + 1) % 10 == 0 && shard_index + 1 < SHARDS {
            let now = ((shard_index + 1) / 10) as u64 * crate::commit_policy::COMMIT_INTERVAL_NS;
            super::measurement::service_at(&fs, now).unwrap();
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
    let mut parent = path_cache::cached_anchor(fs, MOUNT_ID, ROOT_DIR)?;
    path_cache::cached_attrs(&parent)?;
    for component in parents {
        parent = path_cache::cached_step(&parent, component, false)?.0?;
    }
    path_cache::cached_step(&parent, name, true).map(|(_, attrs)| attrs)
}

fn open_parent(fs: &BreenFs<YieldWait>, components: &[&[u8]]) -> std::sync::Arc<crate::vfs::VNode> {
    let (mut parent, attrs) =
        path_cache::open_anchor(fs, MOUNT_ID, ROOT_DIR, OpenCache::Fill).unwrap();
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
