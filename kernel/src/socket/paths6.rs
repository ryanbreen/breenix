//! The sockets with IPV6_RECVPATHMTU: each is told what a path takes when a
//! router says that a packet of this host did not fit there, whoever sent it
//! (RFC 3542 section 11.3). A connected socket hears of its peer's path alone.
//!
//! Lock order: the list, then a socket's options. The list is copied before a
//! socket's state is locked.

use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

use super::object::{Socket, SocketProto};
use crate::net::ip::Ip;
use crate::sync::IrqSpinLock;
use crate::syscall::errno::ENOBUFS;

const SOCK_STREAM: u16 = 1;

static FOLLOWERS: IrqSpinLock<Vec<Weak<Socket>>> = IrqSpinLock::new(Vec::new());
/// Their number, so that a report takes no lock while nobody asked.
static COUNT: AtomicUsize = AtomicUsize::new(0);

fn with_followers<R>(f: impl FnOnce(&mut Vec<Weak<Socket>>) -> R) -> R {
    let mut followers = FOLLOWERS.lock();
    let result = f(&mut followers);
    COUNT.store(followers.len(), Ordering::Release);
    result
}

/// Turn IPV6_RECVPATHMTU on or off. ENOBUFS without the memory for one more. A
/// stream has no message to be told in, so its option is only kept.
pub fn follow(sk: &Arc<Socket>, on: bool) -> Result<(), i32> {
    with_followers(|followers| {
        followers.retain(|weak| weak.as_ptr() != Arc::as_ptr(sk));
        if on && sk.kind != SOCK_STREAM {
            followers.try_reserve(1).map_err(|_| ENOBUFS)?;
            followers.push(Arc::downgrade(sk));
        }
        sk.common.with_opts(|o| o.recvpathmtu = on);
        Ok(())
    })
}

/// `sk` is closed, so nobody refers to it any more.
pub fn forget(sk: &Socket) {
    if sk.common.with_opts(|o| o.recvpathmtu) {
        with_followers(|followers| followers.retain(|weak| weak.strong_count() != 0));
    }
}

/// The path to `to` takes packets of `mtu` bytes at most. Thread or softirq
/// context.
pub fn tell(to: (Ip, u16), mtu: u32) {
    if COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut found = Vec::new();
    with_followers(|followers| {
        // Without memory for the list the sockets miss this report.
        if found.try_reserve_exact(followers.len()).is_ok() {
            found.extend(followers.iter().cloned());
        }
    });
    // Outside the list: dropping the last reference enters it.
    for sk in found.iter().filter_map(Weak::upgrade) {
        let told = match &sk.proto {
            SocketProto::Udp(udp) => udp.path_changed(&sk, to, mtu),
            SocketProto::Icmp6(sock) => sock.path_changed(&sk, to, mtu),
            _ => false,
        };
        if told {
            sk.common.notify_readable();
        }
    }
}
