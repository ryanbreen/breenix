// The sources that this crate shares with the kernel and with libbreenix.
// Under cfg(test) these kernel sources compile hooks that the host-test crates
// call (tools/breenfs-host-tests, tools/vfs-host-tests); this crate's own tests do not.
#[path = "../../../libs/libbreenix/src/crypto/sha256.rs"]
pub mod sha256;
#[cfg_attr(test, allow(dead_code))]
#[path = "../../../kernel/src/fs/breenfs/btree.rs"]
pub mod btree;
#[path = "../../../kernel/src/fs/breenfs/format.rs"]
pub mod format;
#[path = "../../../kernel/src/fs/breenfs/crc32c.rs"]
pub mod crc32c;
#[path = "../../../kernel/src/fs/breenfs/deferred.rs"]
pub mod deferred;
#[path = "../../../kernel/src/random/siphash.rs"]
pub mod siphash;
#[allow(dead_code)] // Some of it is the kernel's alone.
#[path = "../../../kernel/src/fs/breenfs/commit.rs"]
pub mod commit;
#[allow(dead_code)] // Some of it is the kernel's alone.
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
#[path = "../../../kernel/src/fs/breenfs/space.rs"]
pub mod space;
#[path = "../../../kernel/src/fs/breenfs/journal.rs"]
pub mod journal;
#[path = "../../../kernel/src/fs/breenfs/journal_apply.rs"]
pub mod journal_apply;
#[path = "../../../kernel/src/fs/breenfs/front.rs"]
pub mod front;
#[cfg_attr(test, allow(dead_code))]
#[path = "../../../kernel/src/fs/breenfs/txn.rs"]
pub mod txn;
#[path = "../../../kernel/src/block/read_failure.rs"]
pub mod read_failure;
#[path = "../../../kernel/src/block/cache.rs"]
pub mod buffer_cache;
#[path = "../../../kernel/src/fs/breenfs/preempt.rs"]
pub mod preempt;
