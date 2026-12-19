//! One unprivileged exchange. Advance the server by more than the panic
//! threshold, so the command needs -g to reach the protected clock call.
use std::{
    io,
    net::{SocketAddr, UdpSocket},
};

pub fn respond(socket: &UdpSocket, request: &[u8], client: SocketAddr) -> io::Result<()> {
    if bu_sys::user_ids().1 == 0 {
        return Err(io::Error::other(
            "clock denial fixture requires an unprivileged account",
        ));
    }
    if !client.ip().is_loopback()
        || request.len() != 48
        || request[0] != 0x23
        || request[40..] == [0; 8]
    {
        return Err(io::Error::other("expected an NTPv4 client request"));
    }
    let origin = u64::from_be_bytes(request[40..].try_into().unwrap());
    let now = origin.wrapping_add(2000 << 32).to_be_bytes();
    let mut reply = [0; 48];
    reply[..4].copy_from_slice(&[0x24, 1, 6, (-20i8) as u8]);
    reply[12..16].copy_from_slice(b"GPS\0");
    reply[16..24].copy_from_slice(&now);
    reply[24..32].copy_from_slice(&request[40..]);
    reply[32..40].copy_from_slice(&now);
    reply[40..].copy_from_slice(&now);
    socket.send_to(&reply, client)?;
    Ok(())
}
