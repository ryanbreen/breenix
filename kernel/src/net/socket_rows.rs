//! proc_pid_net(5), kdoc networking/proc_net_tcp, and the IPv4 byte
//! order, UDP states and Unix flags observed in tools/bcapture/socket-tables.txt.
use alloc::{string::String, vec::Vec};
use core::fmt::Write;

pub const INET: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n";
pub const UNIX: &str = "Num RefCount Protocol Flags Type St Inode Path\n";

type Endpoint = ([u8; 4], u16);

#[derive(Default)]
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
}

impl Inet {
    pub fn udp(local: Endpoint, peer: Option<Endpoint>, tx: usize, rx: usize) -> Self {
        Self {
            local,
            peer: peer.unwrap_or_default(),
            state: if peer.is_some() { 1 } else { 7 },
            tx,
            rx,
            ..Self::default()
        }
    }

    pub fn append(&self, out: &mut String, slot: usize, uid: u32, ino: u64) -> Result<(), i32> {
        // Includes full width counters, slot and inode even at usize::MAX.
        out.try_reserve(192).map_err(|_| 12)?;
        writeln!(out, "{slot:4}: {:08X}:{:04X} {:08X}:{:04X} {:02X} {:08X}:{:08X} {:02X}:{:08X} {:08X} {uid} {} {ino}",
            u32::from_le_bytes(self.local.0), self.local.1,
            u32::from_le_bytes(self.peer.0), self.peer.1, self.state,
            self.tx, self.rx, self.timer, self.ticks, self.retries, self.probes).map_err(|_| 12)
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
