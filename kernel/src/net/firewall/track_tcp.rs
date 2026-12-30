//! What a watcher between two TCPs knows of their connection.
//!
//! A segment belongs to the connection when its receiver could take it by RFC
//! 9293 (section 3.10.7.4) with RFC 5961's narrower checks of resets and
//! acknowledgments, as far as the watcher knows what each side has sent,
//! acknowledged, and offered. Any other changes nothing here.
//!
//! A connection whose beginning was not seen is taken as it is: its windows'
//! scale is not known, so nothing of it can be told from a forgery.

const FIN: u8 = 1;
const SYN: u8 = 2;
const RST: u8 = 4;
const ACK: u8 = 16;

/// The parts of a segment that matter here.
#[derive(Clone, Copy, Debug)]
pub struct Segment {
    pub seq: u32,
    pub ack: u32,
    pub flags: u8,
    pub window: u16,
    /// How many bytes it carries.
    pub len: u32,
    /// The shift in its window scale option (RFC 7323).
    pub scale: Option<u8>,
}

impl Segment {
    /// The one in a TCP header with its options, before `len` bytes.
    pub fn of(header: &[u8], len: u32) -> Self {
        let word = |at: usize| u32::from_be_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
        let mut segment = Self {
            seq: word(4),
            ack: word(8),
            flags: header[13] & (FIN | SYN | RST | ACK),
            window: u16::from_be_bytes([header[14], header[15]]),
            len,
            scale: None,
        };
        let mut options = &header[20..];
        while let [kind, rest @ ..] = options {
            // End of the list, and no operation: one byte each.
            match (kind, rest) {
                (0, _) => break,
                (1, _) => options = rest,
                (_, [size, ..]) if *size >= 2 && usize::from(*size) <= options.len() => {
                    if let [3, 3, shift, ..] = options {
                        segment.scale = Some((*shift).min(14));
                    }
                    options = &options[usize::from(*size)..];
                }
                _ => break,
            }
        }
        segment
    }

    /// Whether any TCP sends one with these flags.
    pub fn is_real(&self) -> bool {
        matches!(self.flags, SYN | RST | ACK) || matches!(self.flags ^ ACK, SYN | RST | FIN)
    }

    /// Whether it can be the first that is seen of a connection.
    pub fn begins(&self) -> bool {
        matches!(self.flags, SYN | ACK)
    }

    /// The sequence number after all that it carries.
    fn end(&self) -> u32 {
        let marks = u32::from(self.flags & SYN != 0) + u32::from(self.flags & FIN != 0);
        self.seq.wrapping_add(self.len).wrapping_add(marks)
    }
}

/// Whether `a` is later than `b`.
fn after(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

/// What one side has sent and told.
#[derive(Clone, Copy, Debug, Default)]
struct Side {
    /// After the last it has sent.
    end: u32,
    /// The last it has acknowledged, and the end of the furthest window that it
    /// has offered.
    acked: u32,
    edge: u32,
    /// Its widest window.
    window: u32,
    scale: Option<u8>,
    /// After its FIN.
    fin: Option<u32>,
}

impl Side {
    fn asking(syn: &Segment) -> Self {
        Self { end: syn.end(), window: syn.window.into(), scale: syn.scale, ..Self::default() }
    }

    /// It has acknowledged up to `ack`, with room for `window` bytes more.
    fn offers(&mut self, ack: u32, window: u32) {
        self.window = self.window.max(window);
        if after(ack, self.acked) {
            self.acked = ack;
        }
        let edge = ack.wrapping_add(window);
        if after(edge, self.edge) {
            self.edge = edge;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// One side has sent a SYN, and maybe the other one too.
    Asked,
    Crossed,
    /// The other has answered it.
    Answered,
    Open,
    /// One side has ended, the other knows, and it has ended too.
    Ending,
    HalfOver,
    LastAck,
    Over,
    /// The side with this number has reset it.
    Reset(u8),
}

#[derive(Clone, Copy, Debug)]
pub struct Tcp {
    pub stage: Stage,
    /// The one that asked for the connection, or was seen first, and the other.
    sides: [Side; 2],
    /// The first has asked again, for a new connection in this one's place.
    again: Option<Side>,
    /// Its beginning was not seen.
    joined: bool,
}

/// What a segment is to the connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fits {
    Yes,
    No,
    /// It begins a new one.
    Anew,
    /// It is a part, and the last: there was no connection.
    Refused,
}

impl Tcp {
    /// The one that `first` begins.
    pub fn new(first: &Segment) -> Self {
        let joined = first.flags & SYN == 0;
        let stage = if joined { Stage::Open } else { Stage::Asked };
        Self { stage, sides: [Side::asking(first), Side::default()], again: None, joined }
    }

    /// Both sides have sent their SYN, and the first of them ends at `begun`'s.
    fn answered(&mut self, asking: u8, begun: Side, answer: &Segment) {
        let mut sides = [begun, Side::asking(answer)];
        // Windows are scaled when both say so, and those of the SYNs never are.
        if begun.scale.is_none() || answer.scale.is_none() {
            sides.iter_mut().for_each(|side| side.scale = None);
        }
        // A SYN's window begins after the other's SYN.
        sides[0].edge = answer.end().wrapping_add(begun.window);
        sides[0].acked = answer.end();
        sides[1].edge = answer.ack.wrapping_add(answer.window.into());
        sides[1].acked = answer.ack;
        if asking == 1 {
            sides.swap(0, 1);
        }
        (self.sides, self.stage, self.again, self.joined) = (sides, Stage::Answered, None, false);
    }

    /// Take a segment of the side `from`, whose flags are ones that are real.
    pub fn take(&mut self, from: u8, segment: &Segment) -> Fits {
        let (mine, other) = (usize::from(from), usize::from(1 - from));
        let acks = segment.flags & ACK != 0;
        match (self.stage, segment.flags) {
            (Stage::Asked, SYN) if from == 0 => {
                self.sides[0] = Side::asking(segment);
                return Fits::Yes;
            }
            (Stage::Asked, SYN) => {
                self.sides[1] = Side::asking(segment);
                self.stage = Stage::Crossed;
                return Fits::Yes;
            }
            (Stage::Asked | Stage::Crossed, _) if segment.flags == SYN | ACK => {
                if segment.ack != self.sides[other].end || self.stage == Stage::Asked && from == 0 {
                    return Fits::No;
                }
                self.answered(1 - from, self.sides[other], segment);
                return Fits::Yes;
            }
            (Stage::Asked | Stage::Crossed, flags) if flags & RST != 0 => {
                // RFC 9293 section 3.10.7.3: it is good when it is for the SYN.
                let good = if from == 0 { segment.seq == self.sides[0].end } else { acks && segment.ack == self.sides[0].end };
                return if good { Fits::Refused } else { Fits::No };
            }
            // One that never closed its side of an older connection says where
            // it is, and the SYN is sent again after a reset.
            (Stage::Asked, ACK) if from == 1 => return Fits::Yes,
            (Stage::Asked | Stage::Crossed, _) => return Fits::No,
            (Stage::Over, SYN) => return Fits::Anew,
            // Whoever answered does not ask in the same connection.
            (_, SYN) if from == 1 => return Fits::No,
            (Stage::Reset(0), SYN) => return Fits::Anew,
            // The other may know no more of this connection. Its answer tells.
            (_, SYN) => {
                self.again = Some(Side::asking(segment));
                return Fits::Yes;
            }
            _ => {}
        }
        if let Some(begun) = self.again.filter(|begun| from == 1 && segment.ack == begun.end) {
            match segment.flags ^ ACK {
                SYN => {
                    self.answered(0, begun, segment);
                    return Fits::Yes;
                }
                RST => {
                    self.stage = Stage::Reset(from);
                    return Fits::Yes;
                }
                _ => {}
            }
        }
        if self.joined {
            if segment.flags & RST != 0 {
                self.stage = Stage::Reset(from);
            } else if segment.flags & FIN != 0 && self.stage == Stage::Open {
                self.stage = Stage::Ending;
            }
            return Fits::Yes;
        }
        let (me, it) = (self.sides[mine], self.sides[other]);
        let end = segment.end();
        // RFC 9293's test asks for a part of it in the window. What the receiver
        // has already is part of the connection too, up to a window of it, and so
        // is the byte that asks a closed window whether it is open.
        if after(segment.seq, it.edge.wrapping_add(1)) || after(it.acked.wrapping_sub(it.window.max(1)), end) {
            return Fits::No;
        }
        if segment.flags & RST != 0 {
            // RFC 5961 section 3.2: only the very next byte's ends it. Any other
            // is asked about, and comes again.
            if segment.seq == it.acked || segment.seq == me.end {
                self.stage = Stage::Reset(from);
            }
            return Fits::Yes;
        }
        // RFC 5961 section 5.2. The one that asked has only the answer to
        // acknowledge at first, and with less than that it may not have seen it.
        let old = if self.stage == Stage::Answered && from == 0 { 0 } else { me.window.max(1) };
        if !acks || after(segment.ack, it.end) || after(me.acked.wrapping_sub(old), segment.ack) {
            return Fits::No;
        }
        let shift = me.scale.filter(|_| segment.flags & SYN == 0).unwrap_or(0);
        let me = &mut self.sides[mine];
        me.offers(segment.ack, u32::from(segment.window) << shift);
        if after(end, me.end) {
            me.end = end;
        }
        if segment.flags & FIN != 0 {
            me.fin = Some(end);
        }
        self.stage = self.next(from);
        Fits::Yes
    }

    /// The stage after an acknowledgment of the side `from`.
    fn next(&self, from: u8) -> Stage {
        // Whether a side has ended, and whether the other one knows.
        let knows = |side: usize| self.sides[side].fin.map(|fin| !after(fin, self.sides[1 - side].acked));
        match (self.stage, knows(0), knows(1)) {
            (Stage::Reset(by), ..) => Stage::Reset(by),
            (Stage::Answered, None, None) if from == 1 => Stage::Answered,
            (_, None, None) => Stage::Open,
            (_, Some(true), Some(true)) => Stage::Over,
            (_, Some(_), Some(_)) => Stage::LastAck,
            (_, Some(true), None) | (_, None, Some(true)) => Stage::HalfOver,
            _ => Stage::Ending,
        }
    }

    /// Whether both sides have agreed on it, and neither has ended.
    pub fn is_open(&self) -> bool {
        self.stage == Stage::Open
    }

    /// The seconds after which it is forgotten when nothing more comes, as the
    /// kernel documentation of Linux has them ("Netfilter Conntrack Sysfs
    /// variables"). `replied`: both sides have been seen.
    pub fn stays(&self, replied: bool) -> u64 {
        match self.stage {
            Stage::Open if replied => 432_000,
            // Nobody has acknowledged it.
            Stage::Open => 300,
            Stage::Asked | Stage::Crossed | Stage::Ending | Stage::Over => 120,
            Stage::Answered | Stage::HalfOver => 60,
            Stage::LastAck => 30,
            Stage::Reset(_) => 10,
        }
    }
}
