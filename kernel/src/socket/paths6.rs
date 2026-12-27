//! The sockets with IPV6_RECVPATHMTU: each is told what a path takes when a
//! router says that a packet of this host did not fit there, whoever sent it
//! (RFC 3542 section 11.3). A connected socket hears of its peer's path alone.
//!
//! Lock order: the list, then a socket's options. The list is copied, a few
//! sockets at a time, before a socket's state is locked.

use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use super::object::{Socket, SocketProto};
use crate::net::ip::Ip;
use crate::sync::IrqSpinLock;
use crate::syscall::errno::ENOBUFS;

const SOCK_STREAM: u16 = 1;

/// How many followers one hold of the list copies: nothing caps them, and
/// interrupts are masked meanwhile.
const TOLD_AT_ONCE: usize = 32;

/// The sockets by their number (`SockOpts::path_follower`), the last to ask at
/// the end. LAST, which changes under this lock, is the last number given.
static FOLLOWERS: IrqSpinLock<Vec<(u64, Weak<Socket>)>> = IrqSpinLock::new(Vec::new());
static LAST: AtomicU64 = AtomicU64::new(0);
/// How many they are, so that a report takes no lock while nobody asked.
static COUNT: AtomicUsize = AtomicUsize::new(0);

fn with_followers<R>(f: impl FnOnce(&mut Vec<(u64, Weak<Socket>)>) -> R) -> R {
    let mut followers = FOLLOWERS.lock();
    let result = f(&mut followers);
    COUNT.store(followers.len(), Ordering::Release);
    result
}

/// Turn IPV6_RECVPATHMTU on or off. ENOBUFS without the memory for one more. A
/// stream has no message to be told in, so its option is only kept.
pub fn follow(sk: &Arc<Socket>, on: bool) -> Result<(), i32> {
    with_followers(|followers| {
        let mut number = sk.common.with_opts(|o| o.path_follower);
        if !on {
            remove(followers, number);
            number = 0;
        } else if number == 0 && sk.kind != SOCK_STREAM {
            followers.try_reserve(1).map_err(|_| ENOBUFS)?;
            number = LAST.fetch_add(1, Ordering::Relaxed) + 1;
            followers.push((number, Arc::downgrade(sk)));
        }
        sk.common.with_opts(|o| (o.recvpathmtu, o.path_follower) = (on, number));
        Ok(())
    })
}

fn remove(followers: &mut Vec<(u64, Weak<Socket>)>, number: u64) {
    if let Ok(at) = followers.binary_search_by_key(&number, |(number, _)| *number) {
        followers.remove(at);
    }
}

/// `sk` is closed, so nobody refers to it any more.
pub fn forget(sk: &Socket) {
    let number = sk.common.with_opts(|o| o.path_follower);
    if number != 0 {
        with_followers(|followers| remove(followers, number));
    }
}

/// The path to `to` takes packets of `mtu` bytes at most. Thread or softirq
/// context.
pub fn tell(to: (Ip, u16), mtu: u32) {
    if COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    // A socket that asks once this has begun is left out: it can have been told
    // under an earlier number, have read that, and have turned the option off
    // and on again.
    let (mut last, mut newest) = (0, u64::MAX);
    loop {
        let mut found = [const { Weak::<Socket>::new() }; TOLD_AT_ONCE];
        let mut copied = 0;
        with_followers(|followers| {
            newest = newest.min(LAST.load(Ordering::Relaxed));
            let at = followers.partition_point(|(number, _)| *number <= last);
            let next = followers[at..].iter().take_while(|(number, _)| *number <= newest);
            for (slot, (number, weak)) in found.iter_mut().zip(next) {
                *slot = weak.clone();
                last = *number;
                copied += 1;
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
        if copied < TOLD_AT_ONCE {
            return;
        }
    }
}
