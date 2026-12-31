#[allow(dead_code)]
#[path = "../../../kernel/src/net/packet.rs"]
pub mod packet;

pub mod interface {
    pub const MAX_PORTS: usize = 4;
}

pub mod ports {
    pub enum Card {
        VirtioPci(u8),
        VirtioMmio(u8),
    }
    /// The thread that would look at the link is not here.
    pub fn link_changed(_: Card) {}
}
