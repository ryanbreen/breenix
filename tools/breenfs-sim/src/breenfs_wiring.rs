//! The BreenFS kernel modules, wired as tools/vfs-host-tests/src/breenfs.rs wires them, with the commit signal and mount lock public for the simulator.
#[path = "../../../kernel/src/fs/breenfs/btree.rs"]
pub mod btree;
#[path = "../../../kernel/src/fs/breenfs/commit.rs"]
pub mod commit;
pub(crate) use crate::checkpoint;
#[path = "../../../kernel/src/fs/breenfs/commit_policy.rs"]
pub mod commit_policy;
#[path = "../../../kernel/src/fs/breenfs/commit_signal.rs"]
pub mod commit_signal;
#[path = "../../../kernel/src/fs/breenfs/crc32c.rs"]
pub mod crc32c;
#[path = "../../../kernel/src/fs/breenfs/deferred.rs"]
pub mod deferred;
#[path = "../../../kernel/src/fs/breenfs/dirty.rs"]
pub mod dirty;
#[path = "../../../kernel/src/fs/breenfs/format.rs"]
pub mod format;
#[path = "../../../kernel/src/fs/breenfs/mount_lock.rs"]
pub mod mount_lock;
#[path = "../../../kernel/src/fs/breenfs/node_cache.rs"]
pub mod node_cache;
#[path = "../../../kernel/src/fs/breenfs/ops.rs"]
pub mod ops;
#[path = "../../../kernel/src/fs/breenfs/ordered.rs"]
pub mod ordered;
#[path = "../../../kernel/src/fs/breenfs/recover.rs"]
pub mod recover;
#[path = "../../../kernel/src/fs/breenfs/recovery_service.rs"]
pub mod recovery_service;
#[path = "../../../kernel/src/fs/breenfs/reserve.rs"]
pub mod reserve;
#[path = "../../../kernel/src/random/siphash.rs"]
pub mod siphash;
#[path = "../../../kernel/src/fs/breenfs/space.rs"]
pub mod space;
#[path = "../../../kernel/src/fs/breenfs/journal.rs"]
pub mod journal;
#[path = "../../../kernel/src/fs/breenfs/journal_apply.rs"]
pub mod journal_apply;
#[path = "../../../kernel/src/fs/breenfs/front.rs"]
pub mod front;
#[path = "../../../kernel/src/fs/breenfs/txn.rs"]
pub mod txn;
#[path = "../../../kernel/src/fs/breenfs/vfs.rs"]
pub mod vfs;

#[path = "../../../kernel/src/fs/breenfs/abi.rs"]
pub mod abi;
#[path = "../../../kernel/src/fs/breenfs/scrub.rs"]
pub mod scrub;
#[path = "../../../kernel/src/fs/breenfs/mount_args.rs"]
pub mod mount_args;

#[path = "../../../kernel/src/fs/breenfs/preempt.rs"]
pub mod preempt;

#[path = "../../../kernel/src/fs/breenfs/probe.rs"]
pub mod probe;

// The native unmount entry and the root-volume mount (paired generations 3.2).
#[path = "../../../kernel/src/fs/breenfs/mount.rs"]
pub mod mount;

// The device oracle the D2 publication checks in vfs.rs replay through.
#[path = "../../breenfs-host-tests/src/recording.rs"]
pub mod recording;
