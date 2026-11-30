//! Host checks for network code, compiled from the kernel's own files: the
//! virtio-net transmit queue's publication order (virtio 1.2 section 2.7.13),
//! and TCP's initial sequence numbers (RFC 6528) and ephemeral ports (RFC 6056),
//! with the key setup and port draw connection setup runs.
#![cfg(test)]

#[path = "../../../kernel/src/drivers/virtio/net_tx_queue.rs"]
pub mod net_tx_queue;
#[path = "../../../kernel/src/net/tcp_ident.rs"]
mod tcp_ident;
mod random;

mod tcp_ident_checks;
mod tcp_setup_checks;
mod virtio_tx_checks;

extern crate alloc;

#[path = "../../test-support/fail_alloc.rs"]
mod fail_alloc;

mod net;

// ARP posts one notice; the kernel's loggers use the rest of the API.
#[allow(dead_code)]
#[path = "../../../kernel/src/log_notice.rs"]
mod log_notice;

/// The receive-path trace counters ARP bumps; the checks do not read them.
pub mod tracing {
    pub mod providers {
        pub mod net_rx {
            pub fn count_arp() {}
        }
    }
}

/// The monotonic clock the pending-ARP queue reads, held where a check sets it.
pub mod time {
    use core::sync::atomic::{AtomicU64, Ordering};

    pub static NOW_MS: AtomicU64 = AtomicU64::new(0);

    pub fn get_monotonic_time() -> u64 {
        NOW_MS.load(Ordering::Relaxed)
    }

    pub mod timer {
        pub const MS_PER_TICK: u64 = 1;
    }
}

pub mod memory {
    pub use virtio_net_host_tests::memory::dma;
}
