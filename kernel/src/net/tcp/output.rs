//! Ordered work prepared under socket state and submitted without TCP locks.

use super::super::BatchError;
use super::*;

#[derive(Clone, Copy)]
pub(super) struct Control {
    pub segment: Segment,
    options: [u8; 36],
    len: usize,
    mac: Option<[u8; 6]>,
    kind: ControlKind,
    serial: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ControlKind {
    Ack,
    Ordinary,
    Timeout,
    Reset,
}

impl Control {
    pub fn new(segment: Segment, options: &[u8], kind: ControlKind) -> Self {
        let mut bytes = [0; 36];
        bytes[..options.len()].copy_from_slice(options);
        Self {
            segment,
            options: bytes,
            len: options.len(),
            mac: None,
            kind,
            serial: 0,
        }
    }

    pub fn direct(mut self, mac: [u8; 6]) -> Self {
        self.mac = Some(mac);
        self
    }

    pub fn submit(self) -> bool {
        let seg = self.segment;
        let options = &self.options[..self.len];
        if let Some(mac) = self.mac {
            return try_build_segment(&seg, options, [&[], &[]]).is_some_and(|bytes| {
                super::super::try_send_syn_ack(seg.src_ip, seg.dst_ip, mac, seg.ttl, &bytes).is_ok()
            });
        }
        transmit(&seg, options, [&[], &[]])
    }
}

pub(super) struct Controls {
    entries: [Option<Control>; 4],
    serial: u64,
}

impl Default for Controls {
    fn default() -> Self {
        Self {
            entries: [None; 4],
            serial: 0,
        }
    }
}

impl Controls {
    pub fn queue(&mut self, mut work: Control) -> bool {
        let replace_ack = work.kind == ControlKind::Ack;
        let slot = self.entries.iter_mut().find(|entry| {
            entry.is_none()
                || (replace_ack && entry.is_some_and(|item| item.kind == ControlKind::Ack))
        });
        let Some(slot) = slot else {
            return false;
        };
        self.serial = self.serial.wrapping_add(1);
        work.serial = self.serial;
        *slot = Some(work);
        true
    }

    pub fn first(&self) -> Option<Control> {
        self.entries[0]
    }

    pub fn has_ack(&self) -> bool {
        self.entries.iter().flatten().any(|work| work.kind == ControlKind::Ack)
    }

    fn complete(&mut self, control: Control) {
        if self
            .first()
            .is_some_and(|item| item.serial == control.serial)
        {
            self.entries.rotate_left(1);
            *self.entries.last_mut().unwrap() = None;
        }
    }

    pub fn reset_only(&mut self) {
        let reset = self
            .entries
            .iter()
            .flatten()
            .find(|item| item.kind == ControlKind::Reset)
            .copied();
        self.entries = [reset, None, None, None];
    }

    pub fn final_reset(&mut self) -> Option<Control> {
        self.entries[0]
            .take()
            .filter(|item| item.kind == ControlKind::Reset)
    }
}

enum Payload {
    Fragments(Fragments),
    Contiguous(Vec<u8>),
    Empty,
}

enum Commit {
    Control(Control),
    Data {
        len: usize,
        limited: bool,
        new_data: bool,
        offload: Option<u16>,
    },
    Fin,
    Repair(Repair),
}

pub(super) struct DispatchStamp {
    seq: u32,
    at_ms: u64,
}

/// The one reserved output of an incarnation. State publishes this stamp
/// before submission. RX waits in the backlog for the device's disposition,
/// so even an immediate ACK observes the committed flight or the refusal.
pub(super) struct Output {
    segment: Segment,
    payload: Payload,
    commit: Commit,
    stamp_ms: u64,
}

impl Output {
    fn control(work: Control) -> Self {
        Self {
            segment: work.segment,
            payload: Payload::Empty,
            commit: Commit::Control(work),
            stamp_ms: now_ms(),
        }
    }

    fn data(
        conn: &TcpConnection,
        offset: usize,
        len: usize,
        commit: Commit,
    ) -> Result<Self, BatchError> {
        let seq = conn.send_unack.wrapping_add(offset as u32);
        let mut segment = conn.segment(seq, TcpFlags::ack_psh());
        if let Some(up) = conn.snd_up {
            if seq_lt(seq, up) {
                segment.flags.urg = true;
                segment.urgent = up.wrapping_sub(seq).min(u16::MAX as u32) as u16;
            }
        }
        let payload = if let Some(pieces) = conn.tx_buffer.gather(offset, len) {
            Payload::Fragments(pieces)
        } else if matches!(
            commit,
            Commit::Data {
                offload: Some(_),
                ..
            }
        ) {
            return Err(BatchError::Unavailable);
        } else {
            let mut packet = Vec::new();
            packet
                .try_reserve_exact(TCP_HEADER_MIN_SIZE + len)
                .map_err(|_| BatchError::Refused)?;
            packet.resize(TCP_HEADER_MIN_SIZE + len, 0);
            conn.tx_buffer
                .copy_to(offset, &mut packet[TCP_HEADER_MIN_SIZE..]);
            Payload::Contiguous(packet)
        };
        Ok(Self {
            segment,
            payload,
            commit,
            stamp_ms: now_ms(),
        })
    }

    fn fin(conn: &TcpConnection, seq: u32, commit: Commit) -> Self {
        Self {
            segment: conn.segment(seq, TcpFlags::fin_ack()),
            payload: Payload::Empty,
            commit,
            stamp_ms: now_ms(),
        }
    }

    fn stamp(&self) -> DispatchStamp {
        DispatchStamp {
            seq: self.segment.seq,
            at_ms: self.stamp_ms,
        }
    }

    pub fn receive_window_extension(&self, conn: &TcpConnection) -> Option<u32> {
        let flags = self.segment.flags;
        let right = conn.window_right(&self.segment);
        (flags.ack && !flags.rst && seq_lt(conn.recv_right, right)).then_some(right)
    }

    pub fn grows_with_write(&self, mss: u16) -> bool {
        matches!(self.commit, Commit::Data { len, new_data: true, .. } if len < usize::from(mss))
    }

    pub fn submit(&mut self) -> Result<(), BatchError> {
        let seg = &self.segment;
        if let Commit::Control(control) = self.commit {
            return if control.submit() {
                Ok(())
            } else {
                Err(BatchError::Refused)
            };
        }
        let mut contiguous;
        let packet = match &mut self.payload {
            Payload::Empty => {
                return if transmit(seg, &[], [&[], &[]]) {
                    Ok(())
                } else {
                    Err(BatchError::Refused)
                };
            }
            Payload::Contiguous(packet) => packet,
            Payload::Fragments(pieces) => {
                let offload = match self.commit {
                    Commit::Data { offload, .. } => offload,
                    _ => None,
                };
                let mut head = Head::new();
                let header = head.prepend(TCP_HEADER_MIN_SIZE);
                write_segment_header(seg, &[], header);
                let seed =
                    pseudo_header_sum(seg.src_ip, seg.dst_ip, TCP_HEADER_MIN_SIZE + pieces.len());
                let checksum = if offload.is_some() {
                    seed
                } else {
                    checksum_fragments(
                        seed,
                        core::iter::once(&*header).chain(pieces.iter().map(|piece| piece.bytes())),
                    )
                };
                header[16..18].copy_from_slice(&checksum.to_be_bytes());
                match super::super::send_tcp_fragments(
                    seg.src_ip, seg.dst_ip, seg.ttl, head, pieces, offload,
                ) {
                    Err(BatchError::Unavailable) if offload.is_none() => {}
                    result => return result,
                }
                contiguous = try_build_segment(seg, &[], [&[], &[]]).ok_or(BatchError::Refused)?;
                contiguous
                    .try_reserve_exact(pieces.len())
                    .map_err(|_| BatchError::Refused)?;
                for piece in pieces.iter() {
                    contiguous.extend_from_slice(piece.bytes());
                }
                &mut contiguous
            }
        };
        write_segment_header(seg, &[], &mut packet[..TCP_HEADER_MIN_SIZE]);
        packet[16..18].fill(0);
        let checksum = tcp_checksum(seg.src_ip, seg.dst_ip, packet);
        packet[16..18].copy_from_slice(&checksum.to_be_bytes());
        super::super::send_ipv4_from(seg.src_ip, seg.dst_ip, PROTOCOL_TCP, seg.ttl, packet)
            .map_err(|_| BatchError::Refused)
    }

    pub fn finish(self, conn: &mut TcpConnection, result: Result<(), BatchError>) {
        let stamp = conn
            .dispatch
            .take()
            .expect("output owns the dispatch stamp");
        debug_assert_eq!(stamp.seq, self.segment.seq);
        if conn.state == TcpState::Closed && !matches!(self.commit, Commit::Control(_)) {
            return;
        }
        if result.is_err() {
            match self.commit {
                Commit::Control(control) if control.kind == ControlKind::Ack => {
                    RX_ACK_OUTPUT_FAILED.fetch_add(1, Ordering::Relaxed);
                    conn.controls.complete(control);
                    conn.schedule_ack();
                }
                Commit::Control(control) => {
                    conn.controls.complete(control);
                    if control.mac.is_some() {
                        // The direct first SYN+ACK reports allocation failure.
                        RX_ADMISSION_DROPS.fetch_add(1, Ordering::Relaxed);
                        conn.close_now();
                    }
                }
                _ if result == Err(BatchError::Refused) => {
                    conn.tx_blocked = true;
                    conn.arm_retransmit();
                    conn.retry_output = Some(self);
                }
                _ => {}
            }
            return;
        }
        conn.record_window(&self.segment);
        match self.commit {
            Commit::Control(control) => {
                conn.controls.complete(control);
                if control.kind == ControlKind::Timeout {
                    count_resend(Some(Resend::Timeout));
                }
            }
            Commit::Data {
                len,
                limited,
                new_data,
                offload,
            } => {
                if limited {
                    conn.recovery.limited_transmit_sent(len as u32);
                }
                if !new_data {
                    count_resend(conn.resend);
                }
                if let Some(mss) = offload {
                    TX_OFFLOAD_BATCHES.fetch_add(1, Ordering::Relaxed);
                    TX_OFFLOAD_SEGMENTS
                        .fetch_add((len / usize::from(mss)) as u64, Ordering::Relaxed);
                }
                conn.tx_sent += len;
                conn.send_next = conn.send_next.wrapping_add(len as u32);
                conn.tx_blocked = false;
                conn.sent_through_next(stamp.at_ms);
            }
            Commit::Fin => {
                if seq_lt(conn.send_next, conn.send_max) {
                    count_resend(conn.resend);
                }
                conn.fin_seq = Some(conn.send_next);
                conn.send_next = conn.send_next.wrapping_add(1);
                conn.tx_blocked = false;
                conn.sent_through_next(stamp.at_ms);
            }
            Commit::Repair(repair) => {
                conn.repair = None;
                conn.tx_blocked = false;
                conn.rtt_probe = None;
                conn.last_send_ms = stamp.at_ms;
                TX_RETRANSMITTED_SEGMENTS.fetch_add(1, Ordering::Relaxed);
                let counter = match repair {
                    Repair::Fast => &TX_FAST_RETRANSMITS,
                    Repair::PartialAck => &TX_PARTIAL_ACK_RETRANSMITS,
                };
                counter.fetch_add(1, Ordering::Relaxed);
            }
        }
        if !conn.has_output() {
            conn.output_requested = false;
        }
    }
}

impl TcpConnection {
    pub(super) fn prepare_output(
        &mut self,
        batch_limit: Option<usize>,
    ) -> Result<Option<Output>, BatchError> {
        if self.dispatch.is_some() {
            return Ok(None);
        }
        if let Some(control) = self.controls.first() {
            let output = Output::control(control);
            self.dispatch = Some(output.stamp());
            return Ok(Some(output));
        }
        if !self.output_requested {
            return Ok(None);
        }
        if let Some(mut work) = self.retry_output.take() {
            work.stamp_ms = now_ms();
            self.dispatch = Some(work.stamp());
            return Ok(Some(work));
        }
        let work = self.prepare_stream_output(batch_limit)?;
        self.dispatch = work.as_ref().map(Output::stamp);
        if work.is_none() {
            self.output_requested = false;
            self.tx_blocked = false;
            self.arm_retransmit();
        }
        Ok(work)
    }

    fn prepare_stream_output(
        &mut self,
        batch_limit: Option<usize>,
    ) -> Result<Option<Output>, BatchError> {
        if !self.has_output() {
            return Ok(None);
        }
        if let Some(repair) = self.repair {
            let len = self.data_in_flight().min(usize::from(self.mss));
            if len != 0 {
                return Output::data(self, 0, len, Commit::Repair(repair)).map(Some);
            }
            if let Some(fin) = self.fin_seq.filter(|_| !self.fin_acked) {
                return Ok(Some(Output::fin(self, fin, Commit::Repair(repair))));
            }
            self.repair = None;
        }
        let smss = u32::from(self.mss);
        let mss = usize::from(self.mss);
        if self.tx_sent < self.tx_buffer.len()
            && self.send_unack == self.send_max
            && now_ms().saturating_sub(self.last_send_ms) > self.rto_ms
        {
            self.cc.on_idle_restart(smss);
        }
        if self.tx_sent < self.tx_buffer.len() {
            let room = (self.send_window as usize).saturating_sub(self.tx_sent);
            if room == 0 {
                self.arm_retransmit();
                return Ok(None);
            }
            let seq = self.send_next;
            let new_data = !seq_lt(seq, self.send_max);
            let queued = self.tx_buffer.len() - self.tx_sent;
            let mut want = queued.min(mss);
            if !new_data {
                want = want.min(self.send_max.wrapping_sub(seq) as usize);
            }
            let len = want.min(room);
            // RFC 9293 3.7.4: hold short new data while any is in flight.
            if new_data
                && len < mss
                && self.send_unack != self.send_max
                && !self.nodelay
                && !self.fin_queued
                && !self.snd_up.is_some_and(|up| seq_lt(seq, up))
            {
                return Ok(None);
            }
            let allowance = (self.cc.cwnd() as usize).saturating_sub(self.tx_sent);
            let limited = allowance < want && self.tx_sent != 0;
            if limited && (!new_data || !self.recovery.limited_transmit_allows(want as u32, smss)) {
                return Ok(None);
            }
            if !limited && new_data && len == mss && self.snd_up.is_none() {
                let segments = room
                    .min(allowance)
                    .min(queued)
                    .min(batch_limit.unwrap_or(0))
                    / len;
                if segments >= 2 {
                    let len = segments * len;
                    let work = Output::data(
                        self,
                        self.tx_sent,
                        len,
                        Commit::Data {
                            len,
                            limited,
                            new_data,
                            offload: Some(self.mss),
                        },
                    );
                    if !matches!(work, Err(BatchError::Unavailable)) {
                        return work.map(Some);
                    }
                }
            }
            return Output::data(
                self,
                self.tx_sent,
                len,
                Commit::Data {
                    len,
                    limited,
                    new_data,
                    offload: None,
                },
            )
            .map(Some);
        }
        if self.fin_queued && !self.fin_in_flight() && !self.fin_acked {
            return Ok(Some(Output::fin(self, self.send_next, Commit::Fin)));
        }
        Ok(None)
    }
}
