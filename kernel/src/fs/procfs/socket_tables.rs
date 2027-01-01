use alloc::{string::String, vec::Vec};

// proc_pid_net(5) describes a system-wide view. Like TCP, expose metadata
// across UIDs. Resolving a PID's descriptor still requires may_inspect.
//
// The AF_INET6 sockets are in a table of their own, those that carry IPv4
// included.
pub(super) fn udp(v6: bool) -> Result<Vec<u8>, i32> {
    use crate::{
        net::socket_rows::{heading, Inet},
        socket,
    };
    const AF_INET6: u16 = 10;
    let reader = crate::process::namespaces::user_ns();
    let mut out = copy_header(heading(v6))?;
    for (slot, socket) in socket::udp::bound_sockets()?
        .iter()
        .filter_map(|w| w.upgrade())
        .enumerate()
    {
        let socket::object::SocketProto::Udp(udp) = &socket.proto else {
            continue;
        };
        if let Some((local, peer, tx, rx)) = udp.endpoints().filter(|_| (socket.family == AF_INET6) == v6) {
            let (uid, ino) = (reader.uid(socket.common.uid), socket.common.ino());
            Inet::udp(local, peer, tx, rx).append(&mut out, slot, uid, ino, v6)?;
        }
    }
    Ok(out.into_bytes())
}

/// The raw sockets, whose protocol stands where the others have their port.
pub(super) fn raw(v6: bool) -> Result<Vec<u8>, i32> {
    use crate::{
        net::socket_rows::heading,
        socket::{icmp, icmp6, object::SocketProto},
    };
    let reader = crate::process::namespaces::user_ns();
    let mut out = copy_header(heading(v6))?;
    let sockets = if v6 { icmp6::raw_sockets()? } else { icmp::raw_sockets()? };
    for (slot, socket) in sockets.iter().filter_map(|w| w.upgrade()).enumerate() {
        let row = match &socket.proto {
            SocketProto::Icmp(sock) => sock.row(&socket).0,
            SocketProto::Icmp6(sock) => sock.row(&socket).0,
            _ => continue,
        };
        row.append(&mut out, slot, reader.uid(socket.common.uid), socket.common.ino(), v6)?;
    }
    Ok(out.into_bytes())
}

/// The packet sockets. The number of a row stands where Linux shows an address of its
/// own memory.
pub(super) fn packet() -> Result<Vec<u8>, i32> {
    use crate::socket::{object::SocketProto, packet};
    use core::fmt::Write;
    const ROW: usize = 112;
    let reader = crate::process::namespaces::user_ns();
    let mut out = copy_header("sk               RefCnt Type Proto  Iface R Rmem   User   Inode\n")?;
    for (slot, socket) in packet::sockets()?.iter().filter_map(|w| w.upgrade()).enumerate() {
        let SocketProto::Packet(sock) = &socket.proto else { continue };
        let row = sock.row(&socket)?;
        let refs = alloc::sync::Arc::strong_count(&socket) - 1;
        out.try_reserve(ROW).map_err(|_| -12)?;
        writeln!(
            out,
            "{slot:016x} {refs:<6} {:<4} {:04x}   {:<5} {} {:<6} {:<6} {:<6}",
            row.kind, row.protocol, row.index, u8::from(row.running), row.rx, reader.uid(socket.common.uid), row.ino,
        )
        .map_err(|_| -12)?;
    }
    Ok(out.into_bytes())
}

pub(super) fn unix() -> Result<Vec<u8>, i32> {
    use crate::{
        net::socket_rows::{unix_row, UNIX},
        socket::{addr::UnixName, object},
    };
    let mut out = copy_header(UNIX)?.into_bytes();
    for (slot, socket) in object::unix_sockets()?
        .iter()
        .filter_map(|w| w.upgrade())
        .enumerate()
    {
        let object::SocketProto::Unix(unix) = &socket.proto else {
            continue;
        };
        let (name, listening, connected) = unix.proc_state()?;
        let (abstract_name, bytes): (_, &[u8]) = match &name {
            UnixName::Unnamed => (false, &[]),
            UnixName::Path(path) => (false, path),
            UnixName::Abstract(path) => (true, path),
        };
        let refs = alloc::sync::Arc::strong_count(&socket) - 1;
        unix_row(
            &mut out,
            slot,
            refs,
            socket.kind,
            socket.common.ino(),
            listening,
            connected,
            abstract_name,
            bytes,
        )?;
    }
    Ok(out)
}

/// The sockets that have an address, as on Linux. The number of a row stands
/// where Linux shows an address of its own memory.
pub(super) fn netlink() -> Result<Vec<u8>, i32> {
    use crate::socket::netlink;
    use core::fmt::Write;
    const ROW: usize = 128;
    let mut out = copy_header("sk               Eth Pid        Groups   Rmem     Wmem     Dump  Locks    Drops    Inode\n")?;
    for (slot, socket) in netlink::sockets()?.iter().filter_map(|w| w.upgrade()).enumerate() {
        let Some((port, groups, waiting)) = netlink::proc_state(&socket) else {
            continue;
        };
        let refs = alloc::sync::Arc::strong_count(&socket) - 1;
        out.try_reserve(ROW).map_err(|_| -12)?;
        writeln!(
            out,
            "{slot:016x} {:<3} {port:<10} {groups:08x} {waiting:<8} {:<8} {:<5} {refs:<8} {:<8} {}",
            socket.protocol, 0, 0, 0, socket.common.ino(),
        )
        .map_err(|_| -12)?;
    }
    Ok(out.into_bytes())
}

fn copy_header(header: &str) -> Result<String, i32> {
    let mut out = String::new();
    out.try_reserve(header.len()).map_err(|_| -12)?;
    out.push_str(header);
    Ok(out)
}
