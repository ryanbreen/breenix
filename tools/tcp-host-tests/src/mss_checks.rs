//! A connection open when the interface's MTU falls: what it sends from then
//! on must fit, including the data already outstanding.

use crate::harness::{self, data, Flow, SMSS};
use crate::net::{self, interface::Link, tcp};
use core::sync::atomic::Ordering;

#[test]
fn a_smaller_mtu_cuts_outstanding_and_later_segments() {
    let _serial = harness::lock(1_000_000);
    let busy = Flow::connect(40951);
    let idle = Flow::connect(40952);
    let loopback = Flow::loopback(40953);
    busy.write(3 * SMSS as usize);
    assert_eq!(data(&busy.sent()).len(), 3, "the initial window");

    tcp::limit_mss(Link::FIRST, 576);

    // 576 less the 20-byte IPv4 and TCP headers (RFC 9293 3.7.1).
    assert_eq!((busy.info().smss, idle.info().smss), (536, 536));
    assert_eq!(loopback.info().smss, u32::from(tcp::LOOPBACK_MSS), "lo keeps its MTU");
    let mut next = busy.data_start;
    for (seq, len) in data(&busy.sent()) {
        assert!(len <= 536, "a {len}-byte segment on a 576-byte MTU");
        assert_eq!(seq, next, "the outstanding data is sent again in order");
        next = next.wrapping_add(len as u32);
    }
    assert_eq!(next, busy.data_start.wrapping_add(3 * SMSS), "all of it is sent again");
    idle.write(600);
    assert_eq!(data(&idle.sent()), [(idle.data_start, 536)], "a later write fits too");

    // Nor does `lo`'s reach the others.
    tcp::limit_loopback_mss(1500);
    assert_eq!((loopback.info().smss, busy.info().smss), (1460, 536));
    tcp::limit_loopback_mss(65536);
    assert_eq!(loopback.info().smss, 1460);

    // A larger MTU does not raise an open connection's segment size.
    tcp::limit_mss(Link::FIRST, 1500);
    assert_eq!(busy.info().smss, 536);
}

/// The SYN-ACK offers the MSS of the old MTU; the smaller cap still holds.
#[test]
fn an_mtu_lowered_during_the_handshake_holds_after_it() {
    let _serial = harness::lock(1_000_000);
    let flow = Flow::connect_while(40954, || tcp::limit_mss(Link::FIRST, 576));
    assert_eq!(flow.info().smss, 536);
    flow.write(SMSS as usize);
    assert!(data(&flow.sent()).iter().all(|&(_, len)| len <= 536));
}

/// connect(2) ENETUNREACH: without a route no connection starts.
#[test]
fn connecting_without_a_route_is_refused() {
    let _serial = harness::lock(1_000_000);
    net::UNREACHABLE.store(true, Ordering::Relaxed);
    let refused = Flow::start(40955, harness::PEER_IP);
    net::UNREACHABLE.store(false, Ordering::Relaxed);
    assert_eq!(refused, Err(crate::errno::ENETUNREACH));
    Flow::connect(40955);
}
