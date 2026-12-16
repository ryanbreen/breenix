use alloc::{string::String, vec::Vec};

// proc_pid_net(5) describes a system-wide view. Like TCP, expose metadata
// across UIDs. Resolving a PID's descriptor still requires may_inspect.
pub(super) fn udp() -> Result<Vec<u8>, i32> {
    use crate::{
        net::socket_rows::{Inet, INET},
        socket,
    };
    let mut out = copy_header(INET)?;
    for (slot, socket) in socket::udp::bound_sockets()?
        .iter()
        .filter_map(|w| w.upgrade())
        .enumerate()
    {
        let socket::object::SocketProto::Udp(udp) = &socket.proto else {
            continue;
        };
        if let Some((local, peer, tx, rx)) = udp.endpoints() {
            Inet::udp(local, peer, tx, rx).append(
                &mut out,
                slot,
                socket.common.uid,
                socket.common.ino(),
            )?;
        }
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

fn copy_header(header: &str) -> Result<String, i32> {
    let mut out = String::new();
    out.try_reserve(header.len()).map_err(|_| -12)?;
    out.push_str(header);
    Ok(out)
}
