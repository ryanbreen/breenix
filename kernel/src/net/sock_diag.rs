//! sock_diag(7): the TCP sockets, for a netlink socket of NETLINK_SOCK_DIAG.
//! `/proc/net/tcp` has the same rows but no listener's backlog (`tcp::rows`).
//!
//! A program that asks for sockets this does not list gets ENOENT, which a
//! kernel without the family's module answers, and one that asks for a filter
//! gets EOPNOTSUPP. It reads the tables of proc_pid_net(5) then.

use alloc::vec::Vec;

use super::netlink::{queries, unsupported, Answer, DiagRequest, Options, Refusal, Request, SOCK_DIAG_BY_FAMILY};
use super::netlink::{AF_INET, AF_INET6};
use super::{socket_rows::Inet, tcp};
use crate::syscall::errno::ENOENT;

const IPPROTO_TCP: u8 = 6;

/// Answer the requests in `data` for the socket with `port`, as
/// `rtnetlink::answer` does its own.
pub fn answer(data: &[u8], port: u32, options: Options, limit: usize) -> Result<Vec<Vec<u8>>, i32> {
    let mut answer = Answer::new(port, limit);
    for request in queries(data) {
        let result = list(&request, &mut answer);
        answer.end(&request, result, options);
        if answer.failed() {
            break;
        }
    }
    answer.finish()
}

fn list(request: &Request, answer: &mut Answer) -> Result<(), Refusal> {
    if request.kind != SOCK_DIAG_BY_FAMILY || !request.dumps() {
        return Err(unsupported("Only a list of sockets can be asked for here"));
    }
    let wanted = DiagRequest::parse(request)?;
    let v6 = match wanted.family {
        AF_INET => false,
        AF_INET6 => true,
        _ => return Err(ENOENT.into()),
    };
    if wanted.protocol != IPPROTO_TCP {
        return Err(ENOENT.into());
    }
    let rows = tcp::rows_and_info(v6)?.filter(|(row, _, _): &(Inet, _, _)| wanted.states & 1 << row.state != 0);
    let reader = crate::process::namespaces::user_ns();
    for (row, owner, info) in rows {
        let (uid, ino) = tcp::owned_by(owner, &reader);
        answer.socket(request, &wanted, &row, uid, ino, info.as_ref().map(|info| &info[..]));
        if answer.failed() {
            break;
        }
    }
    Ok(())
}
