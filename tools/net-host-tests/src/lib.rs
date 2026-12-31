//! Host checks for network code, compiled from the kernel's own files: the
//! virtio-net transmit queue's publication order (virtio 1.2 section 2.7.13),
//! and TCP's initial sequence numbers (RFC 6528) and ephemeral ports (RFC 6056),
//! with the key setup and port draw connection setup runs.
#![cfg(test)]
#![feature(allocator_api)]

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

/// The errnos the interface table and the ARP cache return.
#[allow(dead_code)]
#[path = "../../../kernel/src/syscall/errno.rs"]
pub mod errno;
pub mod syscall {
    pub use crate::errno;
}

pub mod memory {
    pub use virtio_net_host_tests::memory::dma;
}

#[allow(dead_code)] // The states that netlink names too.
#[path = "../../../kernel/src/net/socket_rows.rs"]
mod socket_rows;
use net::ip;

#[test]
fn udp_states_and_unix_names() {
    use socket_rows::*;
    let v4 = |addr: [u8; 4], port: u16| (ip::Ip::from(addr), port);
    let mut text = String::from(heading(false));
    let mut row = Inet::udp(v4([127,0,0,1], 53), None, 5, 7);
    row.append(&mut text, 0, 1000, 42, false).unwrap();
    assert_eq!(text.lines().nth(1), Some("   0: 0100007F:0035 00000000:0000 07 00000005:00000007 00:00000000 00000000 1000 0 42"));
    row = Inet::udp(v4([0;4], 60), Some(v4([127,0,0,1], 53)), 0, 0);
    row.append(&mut text, 1, 2, 99, false).unwrap();
    assert!(text.contains("0100007F:0035 01 "));
    // As Linux printed them, but for the width of the columns after the
    // retransmissions.
    let mut text = String::from(heading(true));
    let loopback: [u8; 16] = core::array::from_fn(|at| u8::from(at == 15));
    Inet::udp((loopback.into(), 7002), None, 0, 0).append(&mut text, 0, 0, 20173490, true).unwrap();
    Inet::udp(v4([127,0,0,1], 58923), Some(v4([127,0,0,1], 7002)), 0, 0).append(&mut text, 1, 0, 20173491, true).unwrap();
    assert_eq!(text, "  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000000000000000000001000000:1B5A 00000000000000000000000000000000:0000 07 00000000:00000000 00:00000000 00000000 0 0 20173490
   1: 0000000000000000FFFF00000100007F:E62B 0000000000000000FFFF00000100007F:1B5A 01 00000000:00000000 00:00000000 00000000 0 0 20173491\n");
    let mut bytes = UNIX.as_bytes().to_vec();
    unix_row(&mut bytes, 2, 3, 1, 71, true, false, true, b"svc\0x\n").unwrap();
    assert!(bytes.ends_with(b"00000003 00000000 00010000 0001 01 71 @svc@x?\n"));
}
