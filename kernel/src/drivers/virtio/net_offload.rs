//! What a virtio-net driver asks of the device for one transmitted frame (virtio
//! 1.2 section 5.1.6.2), for each of the drivers here.

/// Feature bits (section 5.1.3): the device completes a checksum, and it cuts
/// a TCPv4 frame into segments.
pub const CSUM: u64 = 1 << 0;
pub const HOST_TSO4: u64 = 1 << 11;

/// virtio_net_hdr flags and GSO types (section 5.1.6).
const HDR_F_NEEDS_CSUM: u8 = 1;
const GSO_NONE: u8 = 0;
const GSO_TCPV4: u8 = 1;

pub const ETHERNET_HEADER: usize = 14;
/// The largest frame a TCPv4 segmentation request can describe: an IPv4
/// packet of 65535 bytes behind the Ethernet header.
pub const MAX_TSO_FRAME: usize = ETHERNET_HEADER + 65535;

/// Hardware offload for one transmitted frame (section 5.1.6.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxOffload {
    /// An IPv4 TCP frame whose TCP checksum field holds the pseudo-header sum:
    /// the device completes the checksum and, if the payload is longer than
    /// `mss`, cuts the frame into segments of `mss` payload bytes.
    Tcp4 { mss: u16 },
}

/// The virtio_net_hdr bytes for `offload` on a frame of `frame_len` bytes that
/// begins with `frame`, or why the frame cannot be offloaded by a device with
/// these `features`. The header lengths and the TCP checksum offsets come from the
/// frame itself, checked against it.
pub fn offload_header(
    features: u64,
    frame: &[u8],
    frame_len: usize,
    offload: TxOffload,
) -> Result<[u8; 12], &'static str> {
    let TxOffload::Tcp4 { mss } = offload;
    if features & CSUM == 0 {
        return Err("checksum offload not negotiated");
    }
    if mss == 0 || frame.len() < ETHERNET_HEADER + 20 || frame[12..14] != [0x08, 0x00] {
        return Err("not an IPv4 frame");
    }
    let ip = &frame[ETHERNET_HEADER..];
    let ihl = usize::from(ip[0] & 0x0f) * 4;
    let total = usize::from(u16::from_be_bytes([ip[2], ip[3]]));
    if ip[0] >> 4 != 4
        || ihl < 20
        || ip[9] != 6
        || total != frame_len - ETHERNET_HEADER
        || ip.len() < ihl + 20
    {
        return Err("not a whole IPv4 TCP packet");
    }
    let tcp_header = usize::from(ip[ihl + 12] >> 4) * 4;
    let headers = ETHERNET_HEADER + ihl + tcp_header;
    if tcp_header < 20 || headers > frame.len() {
        return Err("TCP header runs past the frame");
    }
    let segment = frame_len - headers > usize::from(mss);
    if segment && (features & HOST_TSO4 == 0 || frame_len > MAX_TSO_FRAME) {
        return Err("segmentation offload cannot take this frame");
    }
    let csum_start = (ETHERNET_HEADER + ihl) as u16;
    let mut h = [0u8; 12];
    h[0] = HDR_F_NEEDS_CSUM;
    h[1] = if segment { GSO_TCPV4 } else { GSO_NONE };
    h[2..4].copy_from_slice(&(headers as u16).to_le_bytes());
    h[4..6].copy_from_slice(&(if segment { mss } else { 0 }).to_le_bytes());
    h[6..8].copy_from_slice(&csum_start.to_le_bytes());
    h[8..10].copy_from_slice(&16u16.to_le_bytes());
    Ok(h)
}

/// Why a frame with an offload was not sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OffloadError {
    /// The frame or the negotiated features cannot carry this offload; the
    /// caller sends the frame in software instead.
    Unsupported(&'static str),
    /// The device is not ready or its queue is full; try again later.
    Device(&'static str),
}
