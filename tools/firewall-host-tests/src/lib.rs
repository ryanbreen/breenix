//! Host checks of the kernel's packet filter (kernel/src/net/firewall), compiled
//! from the kernel's own files: nftables' messages, the checks of rules, sets,
//! the table of connections, and how a ruleset is replaced under its readers.
//! What packets and Debian's nft get of it is tools/firewall-suite's.
#![cfg(test)]
#![feature(allocator_api)]

extern crate alloc;

mod connections;
mod messages;
mod readers;
mod rules;
mod support;
mod translation;

#[path = "../../../kernel/src/net/firewall/expr.rs"]
mod expr;
#[path = "../../../kernel/src/net/firewall/log.rs"]
mod log;
#[path = "../../../kernel/src/net/firewall/nat.rs"]
mod nat;
#[path = "../../../kernel/src/net/firewall/nfnetlink.rs"]
mod nfnetlink;
#[path = "../../../kernel/src/net/firewall/ruleset.rs"]
mod ruleset;
#[path = "../../../kernel/src/net/firewall/run.rs"]
mod run;
#[path = "../../../kernel/src/net/firewall/set.rs"]
mod set;
#[path = "../../../kernel/src/net/firewall/snapshot.rs"]
mod snapshot;
#[path = "../../../kernel/src/net/firewall/track.rs"]
mod track;
#[path = "../../../kernel/src/net/firewall/track_tcp.rs"]
mod track_tcp;
#[path = "../../../kernel/src/net/firewall/wire.rs"]
mod wire;

#[path = "../../test-support/damage.rs"]
mod damage;
#[path = "../../test-support/fail_alloc.rs"]
mod fail_alloc;
#[path = "../../test-support/masked.rs"]
mod masked;

pub mod sync {
    pub use crate::masked::IrqSpinLock;
}
#[path = "../../../kernel/src/random/siphash.rs"]
pub mod siphash;
pub mod random {
    pub use crate::siphash;
}
#[allow(dead_code)]
#[path = "../../../kernel/src/syscall/errno.rs"]
pub mod errno;
pub mod syscall {
    pub use crate::errno;
}
