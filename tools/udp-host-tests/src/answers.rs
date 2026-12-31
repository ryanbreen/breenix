//! What the sender of a packet is told that rules reject, as the kernel tells it.
pub mod expr {
    #[allow(dead_code)] // The checks here are of resets.
    pub enum Reject {
        Unreachable(u8),
        Reset,
        Either(u8),
    }
}
pub mod track {
    pub use super::super::firewall::Seen;
    pub const INVALID: u32 = 1;
    pub const RELATED: u32 = 4;
    pub const NEW: u32 = 8;
}
#[path = "../../../kernel/src/net/firewall/reject.rs"]
pub mod reject;
