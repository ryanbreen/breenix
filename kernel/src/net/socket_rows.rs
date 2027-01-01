//! proc_pid_net(5), kdoc networking/proc_net_tcp, and the IPv4 byte
//! order, UDP states and Unix flags observed in tools/bcapture/socket-tables.txt.
use alloc::{string::String, vec::Vec};
use core::fmt::Write;

use super::ip::Ip;

const INET: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n";
const INET6: &str = "  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n";
pub const UNIX: &str = "Num RefCount Protocol Flags Type St Inode Path\n";

/// The heading of the tables of IPv4 sockets, or of IPv6 ones.
pub fn heading(v6: bool) -> &'static str {
    if v6 { INET6 } else { INET }
}

type Endpoint = (Ip, u16);

/// The state of a socket that listens.
pub const LISTEN: u8 = 10;

/// An address as its table prints it: 32 bits at a time, each in the
/// processor's order.
fn address(out: &mut String, (addr, port): Endpoint, v6: bool) -> core::fmt::Result {
    for word in addr.as_v6().chunks_exact(4).skip(if v6 { 0 } else { 3 }) {
        write!(out, "{:08X}", u32::from_le_bytes([word[0], word[1], word[2], word[3]]))?;
    }
    write!(out, ":{port:04X} ")
}

pub struct Inet {
    pub local: Endpoint,
    pub peer: Endpoint,
    pub state: u8,
    pub tx: usize,
    pub rx: usize,
    pub timer: u8,
    pub ticks: u64,
    pub retries: u32,
    pub probes: u32,
    /// What is shut: 1 for receiving, and 2 for sending. It is in no table.
    pub shut: u8,
    /// Whether its program has closed it. That is in no table either.
    pub orphaned: bool,
}

impl Inet {
    /// A socket at `local` in `state`, with no peer and nothing queued.
    pub fn new(local: Endpoint, state: u8) -> Self {
        let peer = (Ip::ANY_V6, 0);
        Self { local, peer, state, tx: 0, rx: 0, timer: 0, ticks: 0, retries: 0, probes: 0, shut: 0, orphaned: false }
    }

    pub fn udp(local: Endpoint, peer: Option<Endpoint>, tx: usize, rx: usize) -> Self {
        let mut row = Self { tx, rx, ..Self::new(local, 7) };
        if let Some(peer) = peer {
            (row.peer, row.state) = (peer, 1);
        }
        row
    }

    /// Append the row, of an IPv6 socket's table when `v6`.
    pub fn append(&self, out: &mut String, slot: usize, uid: u32, ino: u64, v6: bool) -> Result<(), i32> {
        // Includes full width counters, slot and inode even at usize::MAX.
        out.try_reserve(if v6 { 240 } else { 192 }).map_err(|_| 12)?;
        write!(out, "{slot:4}: ")
            .and_then(|()| address(out, self.local, v6))
            .and_then(|()| address(out, self.peer, v6))
            .and_then(|()| writeln!(out, "{:02X} {:08X}:{:08X} {:02X}:{:08X} {:08X} {uid} {} {ino}",
                self.state, self.tx, self.rx, self.timer, self.ticks, self.retries, self.probes))
            .map_err(|_| 12)
    }
}

pub fn unix_row(
    out: &mut Vec<u8>,
    slot: usize,
    refs: usize,
    kind: u16,
    ino: u64,
    listening: bool,
    connected: bool,
    abstract_name: bool,
    name: &[u8],
) -> Result<(), i32> {
    let mut prefix = String::new();
    prefix.try_reserve(112).map_err(|_| 12)?;
    let flags = if listening { 0x10000 } else { 0 };
    let state = if connected { 3 } else { 1 };
    write!(
        prefix,
        "{slot:08x}: {refs:08X} 00000000 {flags:08X} {kind:04X} {state:02X} {ino}"
    )
    .map_err(|_| 12)?;
    out.try_reserve(prefix.len() + name.len() + 3)
        .map_err(|_| 12)?;
    out.extend_from_slice(prefix.as_bytes());
    if abstract_name || !name.is_empty() {
        out.push(b' ');
        if abstract_name {
            out.push(b'@');
        }
        // Keep non-UTF-8 names byte-exact and prevent forged rows.
        out.extend(name.iter().map(|&b| match b {
            0 => b'@',
            b'\n' | b'\r' => b'?',
            _ => b,
        }));
    }
    out.push(b'\n');
    Ok(())
}
