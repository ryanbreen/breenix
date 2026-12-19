//! Receive aggregation for one batch of frames from a virtio-net receive queue
//! (VirtIO 1.2 section 5.1.6.4).
//!
//! In-order data segments of one connection that arrive in the same batch,
//! carrying the same acknowledgement and window and no flag but ACK or PSH,
//! become one receive unit before TCP sees them: TCP checks, queues and
//! acknowledges the unit once (RFC 9293 3.10.7.4 treats it as one segment
//! whose text is the segments' text joined). Each segment's checksum is
//! still checked on its own. Readable notices to sockets wait for the end of
//! the batch, so a reader is woken once per batch however many units it took.

use super::super::interface::Link;
use super::super::ipv4::Ipv4Packet;
use super::super::packet::{Fragments, MAX_FRAGMENTS};
use super::{
    handle_segment, parse_input, with_connection_notify, ConnectionId, Inbound, TcpHeader,
    TcpInput,
};

/// Connections a batch can owe a notice at once; one more takes its notice
/// at once, as an unbatched segment does.
const OWED: usize = 8;

/// Connections whose readable notices wait for the end of the batch.
struct Owed {
    ids: [Option<ConnectionId>; OWED],
}

impl Owed {
    const fn new() -> Self {
        Self { ids: [None; OWED] }
    }

    /// Hold `id`'s notice for the end of the batch. False when there is no
    /// room: the caller delivers it now.
    fn defer(&mut self, id: ConnectionId) -> bool {
        for slot in &mut self.ids {
            match slot {
                Some(owed) if *owed == id => return true,
                None => {
                    *slot = Some(id);
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    /// Deliver each held notice. A notice another context already took (a
    /// reader finishing its read takes it) is not delivered twice.
    fn settle(&mut self) {
        for slot in &mut self.ids {
            let Some(id) = slot.take() else { break };
            with_connection_notify(&id, |_| ());
        }
    }
}

/// The run of segments being joined.
struct Unit {
    link: Link,
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    /// The first segment's header, with PSH and the length of the whole run.
    header: TcpHeader,
    next_seq: u32,
    payload: Fragments,
    segments: u32,
}

impl Unit {
    /// Whether this segment continues the run.
    fn continues(&self, ip: &Ipv4Packet, header: &TcpHeader, len: usize) -> bool {
        joinable(header, len)
            && ip.link == self.link
            && ip.src_ip == self.src_ip
            && ip.dst_ip == self.dst_ip
            && header.src_port == self.header.src_port
            && header.dst_port == self.header.dst_port
            && header.seq_num == self.next_seq
            && header.ack_num == self.header.ack_num
            && header.window_size == self.header.window_size
    }
}

/// A data segment with no flag but ACK and PSH. A SYN, FIN, RST or URG goes to
/// TCP on its own, after the run before it.
fn joinable(header: &TcpHeader, len: usize) -> bool {
    let flags = &header.flags;
    len != 0 && flags.ack && !flags.syn && !flags.fin && !flags.rst && !flags.urg
}

/// One receive batch. Feed it each TCP segment in arrival order with `add`,
/// then call `finish` before the driver's buffers are offered again.
pub struct RxBatch {
    unit: Option<Unit>,
    owed: Owed,
}

impl RxBatch {
    pub const fn new() -> Self {
        Self {
            unit: None,
            owed: Owed::new(),
        }
    }

    /// A TCP segment that starts `offset` bytes into `data` and runs `len`
    /// bytes. With `replenished`, the frames are TCP's to keep; otherwise the
    /// driver reuses them once the batch ends, so the segment goes to TCP now,
    /// which copies what it keeps.
    pub fn add(
        &mut self,
        ip: &Ipv4Packet,
        data: &Fragments,
        offset: usize,
        len: usize,
        replenished: bool,
    ) {
        let input = TcpInput::Owned {
            data,
            offset,
            len,
            replenished,
        };
        let Some((header, payload)) = parse_input(ip, input) else {
            return;
        };
        let Inbound::Owned {
            offset: body,
            len: body_len,
            ..
        } = &payload
        else {
            unreachable!("an owned segment parses to an owned payload");
        };
        let (body, body_len) = (*body, *body_len);
        if let Some(unit) = self.unit.as_mut() {
            if replenished && unit.continues(ip, &header, body_len) {
                if let Ok(pieces) = data.try_slice(body, body_len) {
                    if unit.payload.count() + pieces.count() <= MAX_FRAGMENTS {
                        for piece in pieces.iter() {
                            let _ = unit.payload.try_push(piece.clone());
                        }
                        unit.header.flags.psh |= header.flags.psh;
                        unit.header.payload_len += body_len;
                        unit.next_seq = unit.next_seq.wrapping_add(body_len as u32);
                        unit.segments += 1;
                        return;
                    }
                }
            }
        }
        self.flush();
        if replenished && joinable(&header, body_len) {
            if let Ok(pieces) = data.try_slice(body, body_len) {
                self.unit = Some(Unit {
                    link: ip.link,
                    src_ip: ip.src_ip,
                    dst_ip: ip.dst_ip,
                    next_seq: header.seq_num.wrapping_add(body_len as u32),
                    header,
                    payload: pieces,
                    segments: 1,
                });
                return;
            }
        }
        handle_segment(ip.link, ip.src_ip, ip.dst_ip, &header, &payload, 1, |id| {
            self.owed.defer(id)
        });
    }

    /// Hand the run being joined to TCP.
    pub fn flush(&mut self) {
        let Some(unit) = self.unit.take() else {
            return;
        };
        let payload = Inbound::Owned {
            data: &unit.payload,
            offset: 0,
            len: unit.payload.len(),
            replenished: true,
        };
        handle_segment(
            unit.link,
            unit.src_ip,
            unit.dst_ip,
            &unit.header,
            &payload,
            unit.segments,
            |id| self.owed.defer(id),
        );
    }

    /// End the batch: the last run goes to TCP, then each socket owed a
    /// notice gets one.
    pub fn finish(&mut self) {
        self.flush();
        self.owed.settle();
    }
}

impl Drop for RxBatch {
    fn drop(&mut self) {
        self.finish();
    }
}
