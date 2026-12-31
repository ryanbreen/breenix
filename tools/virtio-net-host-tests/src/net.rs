#[allow(dead_code)]
#[path = "../../../kernel/src/net/packet.rs"]
pub mod packet;

pub mod interface {
    pub const CARDS: usize = 4;
}

pub mod ports {
    use std::sync::atomic::{AtomicUsize, Ordering};
    /// The send queues that have no room, as the driver said.
    pub static FULL: AtomicUsize = AtomicUsize::new(0);
    pub fn note_full(_: Card, full: bool) {
        if full {
            FULL.fetch_add(1, Ordering::SeqCst);
        } else {
            FULL.fetch_sub(1, Ordering::SeqCst);
        }
    }
    pub enum Card {
        VirtioPci(u8),
        VirtioMmio(u8),
    }
    /// The thread that would look at the link is not here.
    pub fn link_changed(_: Card) {}
}
