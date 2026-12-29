//! Host boundary for the production BreenFS adapter's teardown checks.
#[path = "../../../kernel/src/fs/attrs.rs"]
pub mod attrs;
#[path = "../../../kernel/src/fs/errno.rs"]
pub mod errno;
#[path = "../../../kernel/src/syscall/errno.rs"]
pub mod syscall_errno;
#[path = "../../vfs-host-tests/src/userptr.rs"]
pub mod host_userptr;
#[path = "../../../kernel/src/syscall/plain_data.rs"]
pub mod plain_data;
pub mod syscall {
    pub use super::host_userptr as userptr;
    pub use super::plain_data;
    pub use crate::syscall_errno as errno;
}
#[path = "../../vfs-host-tests/src/attribute_support.rs"]
mod attribute_support;
pub struct HostCwd;
impl HostCwd {
    pub fn umask_and_chrooted(&self) -> (u32, bool) { (0, false) }
    pub fn share(&self) -> Self { HostCwd }
}
#[allow(dead_code)]
#[path = "../../test-support/namespaces.rs"]
pub mod namespaces;
#[path = "../../../kernel/src/process/capability.rs"]
pub mod capability;
#[path = "../../../kernel/src/process/credentials.rs"]
pub mod credentials;
#[path = "../../../kernel/src/fs/permissions.rs"]
pub mod permissions;
pub use attribute_support::{process, task, test_control};
#[path = "../../../kernel/src/fs/vfs/mod.rs"]
pub mod vfs;
pub mod fs {
    pub use crate::{attrs, errno, permissions, vfs};
    // `vfs::swap_files` asks which thread writes to the file of an area.
    pub mod breenfs {
        pub use crate::node_cache;
    }
}
#[path = "test_clock.rs"]
pub mod time;
// The readahead window and budget (E3-5), which the mapping entry points use.
#[path = "../../../kernel/src/memory/readahead.rs"]
pub mod page_readahead;
// The FileCache's radix tree and LRU lists (E3-6), which the cache uses.
#[path = "../../../kernel/src/memory/page_tree.rs"]
pub mod cache_tree;
#[path = "../../../kernel/src/memory/lru.rs"]
pub mod cache_lru;
// The dirty limit and its charge (E3-9), which BreenFS admission uses.
#[path = "../../../kernel/src/memory/dirty_limit.rs"]
pub mod page_dirty_limit;
// What a commit that ran out of memory asks for.
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/oom_score.rs"]
pub mod page_oom_score;
// The mapping fixture executes the production writeback traversal and copy.
pub mod memory {
    pub fn physical_memory_offset() -> HostOffset { HostOffset }
    pub struct HostOffset;
    impl HostOffset { pub fn as_u64(&self) -> u64 { 0 } }
    pub use super::page_readahead as readahead;
    pub use super::cache_tree as page_tree;
    pub use super::cache_lru as lru;
    pub use super::page_dirty_limit as dirty_limit;
    pub use super::page_oom_score as oom_score;
    pub mod file_map { include!("mapping_support.rs"); }
}
