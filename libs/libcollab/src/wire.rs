//! Pure, length-delimited collaboration messages. Integers are little-endian.
extern crate alloc;
use alloc::{sync::Arc, vec::Vec};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    BadMagic,
    BadLength,
    BadValue,
    UnknownType(u8),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodeError;
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DrawOp {
    StrokeSegment {
        gesture: u32,
        tool: u8,
        x0: i16, y0: i16, x1: i16, y1: i16,
        width: u8,
        color: [u8; 3],
    },
    Pencil {
        x0: i16,
        y0: i16,
        x1: i16,
        y1: i16,
        color: [u8; 3],
    },
    Brush {
        x0: i16,
        y0: i16,
        x1: i16,
        y1: i16,
        width: u8,
        color: [u8; 3],
    },
    Eraser {
        x0: i16,
        y0: i16,
        x1: i16,
        y1: i16,
        width: u8,
    },
    Line {
        x0: i16,
        y0: i16,
        x1: i16,
        y1: i16,
        color: [u8; 3],
    },
    Rectangle {
        x: i16,
        y: i16,
        width: i16,
        height: i16,
        color: [u8; 3],
    },
    Circle {
        x: i16,
        y: i16,
        radius: i16,
        color: [u8; 3],
    },
    Fill {
        x: i16,
        y: i16,
        color: [u8; 3],
    },
    Clear,
    Undo,
    /// A segment of a stroke, or a fill at the first of its two points, with a texture, by the tool's
    /// number in `Presence`. The segments of one stroke share their `gesture`.
    Textured {
        gesture: u32,
        tool: u8,
        width: u8,
        texture: u8,
        color: [u8; 3],
        x0: i16, y0: i16, x1: i16, y1: i16,
    },
    /// Some rows of a text, as its writer's machine drew the letters, so that nobody else needs the
    /// font: how much of each pixel from `(x, y)` on they cover (`crate::coverage`). The parts of one
    /// text share their `gesture`.
    Letters {
        gesture: u32,
        texture: u8,
        color: [u8; 3],
        x: i16, y: i16,
        width: u16, height: u16,
        /// Shared by every copy of the operation, of which a session keeps several.
        coverage: Arc<[u8]>,
    },
    /// A whole line, rectangle, circle, or polygon, by the tool's number in `Presence`: its two points,
    /// or a polygon's corners, the last of which joins the first.
    Shape {
        tool: u8,
        width: u8,
        style: u8,
        texture: u8,
        color: [u8; 3],
        points: Vec<(i16, i16)>,
    },
}
impl DrawOp {
    /// What the parts of one stroke, one text, or one picture share.
    pub fn gesture(&self) -> Option<u32> {
        match self {
            Self::StrokeSegment { gesture, .. } | Self::Textured { gesture, .. } | Self::Letters { gesture, .. } => Some(*gesture),
            _ => None,
        }
    }
}
/// How many textures there are; 0 is a plain color.
pub const TEXTURES: u8 = 11;
/// The widest line, in pixels.
pub const MAX_WIDTH: u8 = 100;
/// How many styles a shape comes in: an outline, filled, and filled with an outline.
pub const STYLES: u8 = 3;
/// The most corners of a polygon.
pub const MAX_CORNERS: usize = 200;
/// Whether a line can be that wide.
pub fn is_width(width: u8) -> bool { (1..=MAX_WIDTH).contains(&width) }
/// The most points of a stroke in progress that a message carries.
pub const MAX_POINTS: usize = 2048;
/// Where somebody points and what they are drawing: no part of the drawing. Each one replaces the
/// one before it, so a receiver that gets only some of them still shows the newest state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Presence {
    /// The image's pixel under the pointer, while it is on the image.
    pub at: Option<(i16, i16)>,
    pub tool: u8,
    /// How wide the tool's line is, and the style of its shapes.
    pub width: u8,
    pub style: u8,
    pub color: [u8; 3],
    pub texture: u8,
    /// The stroke in progress, from its press; empty without one. A polygon has the corners set so
    /// far and where the next one would go, and a hand that pulls has its press and where it is now.
    pub points: Vec<(i16, i16)>,
}
impl Default for Presence {
    /// Nobody there, with nothing in hand.
    fn default() -> Self {
        Self { at: None, tool: 0, width: 1, style: 0, color: [0; 3], texture: 0, points: Vec::new() }
    }
}
impl Presence {
    /// Whether every value is one that a Gus Kit with an image of that size sends.
    pub fn valid(&self, width: usize, height: usize) -> bool {
        self.tool <= 9 && is_width(self.width) && self.style < STYLES && self.texture < TEXTURES && self.at.iter().chain(&self.points).all(|&(x, y)| {
            x >= 0 && y >= 0 && (x as usize) < width && (y as usize) < height
        })
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Hello {
        version: u16,
        name: Vec<u8>,
    },
    Welcome {
        peer: u8,
        width: u16,
        height: u16,
    },
    JoinRefused {
        reason: Vec<u8>,
    },
    SyncChunk {
        offset: u32,
        data: Vec<u8>,
    },
    /// The drawing is whole: its picture came before this, and so did each `Apply` that the log had.
    SyncEnd,
    Op {
        local: u32,
        op: DrawOp,
    },
    Ack {
        local: u32,
        global: u64,
    },
    Refused {
        local: u32,
        reason: Vec<u8>,
    },
    Apply {
        global: u64,
        peer: u8,
        local: u32,
        op: DrawOp,
    },
    PeerJoined {
        peer: u8,
        name: Vec<u8>,
    },
    PeerLeft {
        peer: u8,
        reason: Vec<u8>,
    },
    Bye,
    /// `peer` is whose presence it is; the host sets it.
    Presence {
        peer: u8,
        presence: Presence,
    },
    /// The answer to one `Presence` of `peer`, which makes room for the next.
    Seen {
        peer: u8,
    },
}
fn put_drawop(v: &DrawOp, b: &mut Vec<u8>) {
    match v {
        DrawOp::StrokeSegment { gesture, tool, x0, y0, x1, y1, width, color } => {
            b.push(10);
            b.extend_from_slice(&gesture.to_le_bytes());
            b.push(*tool);
            for n in [x0, y0, x1, y1] { b.extend_from_slice(&n.to_le_bytes()); }
            b.push(*width);
            b.extend_from_slice(color);
        }
        DrawOp::Pencil {
            x0,
            y0,
            x1,
            y1,
            color,
        } => {
            b.push(1);
            b.extend_from_slice(&x0.to_le_bytes());
            b.extend_from_slice(&y0.to_le_bytes());
            b.extend_from_slice(&x1.to_le_bytes());
            b.extend_from_slice(&y1.to_le_bytes());
            b.extend_from_slice(color);
        }
        DrawOp::Brush {
            x0,
            y0,
            x1,
            y1,
            width,
            color,
        } => {
            b.push(2);
            b.extend_from_slice(&x0.to_le_bytes());
            b.extend_from_slice(&y0.to_le_bytes());
            b.extend_from_slice(&x1.to_le_bytes());
            b.extend_from_slice(&y1.to_le_bytes());
            b.push(*width);
            b.extend_from_slice(color);
        }
        DrawOp::Eraser {
            x0,
            y0,
            x1,
            y1,
            width,
        } => {
            b.push(3);
            b.extend_from_slice(&x0.to_le_bytes());
            b.extend_from_slice(&y0.to_le_bytes());
            b.extend_from_slice(&x1.to_le_bytes());
            b.extend_from_slice(&y1.to_le_bytes());
            b.push(*width);
        }
        DrawOp::Line {
            x0,
            y0,
            x1,
            y1,
            color,
        } => {
            b.push(4);
            b.extend_from_slice(&x0.to_le_bytes());
            b.extend_from_slice(&y0.to_le_bytes());
            b.extend_from_slice(&x1.to_le_bytes());
            b.extend_from_slice(&y1.to_le_bytes());
            b.extend_from_slice(color);
        }
        DrawOp::Rectangle {
            x,
            y,
            width,
            height,
            color,
        } => {
            b.push(5);
            b.extend_from_slice(&x.to_le_bytes());
            b.extend_from_slice(&y.to_le_bytes());
            b.extend_from_slice(&width.to_le_bytes());
            b.extend_from_slice(&height.to_le_bytes());
            b.extend_from_slice(color);
        }
        DrawOp::Circle {
            x,
            y,
            radius,
            color,
        } => {
            b.push(6);
            b.extend_from_slice(&x.to_le_bytes());
            b.extend_from_slice(&y.to_le_bytes());
            b.extend_from_slice(&radius.to_le_bytes());
            b.extend_from_slice(color);
        }
        DrawOp::Fill { x, y, color } => {
            b.push(7);
            b.extend_from_slice(&x.to_le_bytes());
            b.extend_from_slice(&y.to_le_bytes());
            b.extend_from_slice(color);
        }
        DrawOp::Clear => {
            b.push(8);
        }
        DrawOp::Undo => {
            b.push(9);
        }
        DrawOp::Textured { gesture, tool, width, texture, color, x0, y0, x1, y1 } => {
            b.push(11);
            b.extend_from_slice(&gesture.to_le_bytes());
            b.extend_from_slice(&[*tool, *width, *texture]);
            b.extend_from_slice(color);
            for n in [x0, y0, x1, y1] { b.extend_from_slice(&n.to_le_bytes()); }
        }
        DrawOp::Letters { gesture, texture, color, x, y, width, height, coverage } => {
            b.push(12);
            b.extend_from_slice(&gesture.to_le_bytes());
            b.push(*texture);
            b.extend_from_slice(color);
            for n in [x, y] { b.extend_from_slice(&n.to_le_bytes()); }
            for n in [width, height] { b.extend_from_slice(&n.to_le_bytes()); }
            b.extend_from_slice(coverage);
        }
        DrawOp::Shape { tool, width, style, texture, color, points } => {
            b.extend_from_slice(&[13, *tool, *width, *style, *texture]);
            b.extend_from_slice(color);
            put_points(points, b);
        }
    }
}
/// Points, after how many there are.
fn put_points(points: &[(i16, i16)], b: &mut Vec<u8>) {
    b.extend_from_slice(&(points.len() as u16).to_le_bytes());
    for &(x, y) in points {
        b.extend_from_slice(&x.to_le_bytes());
        b.extend_from_slice(&y.to_le_bytes());
    }
}
fn put_message(v: &Message, b: &mut Vec<u8>) -> u8 {
    match v {
        Message::Hello { version, name } => {
            b.extend_from_slice(&version.to_le_bytes());
            b.extend_from_slice(name);
            1
        }
        Message::Welcome {
            peer,
            width,
            height,
        } => {
            b.push(*peer);
            b.extend_from_slice(&width.to_le_bytes());
            b.extend_from_slice(&height.to_le_bytes());
            2
        }
        Message::JoinRefused { reason } => {
            b.extend_from_slice(reason);
            3
        }
        Message::SyncChunk { offset, data } => {
            b.extend_from_slice(&offset.to_le_bytes());
            b.extend_from_slice(data);
            4
        }
        Message::SyncEnd => 5,
        Message::Op { local, op } => {
            b.extend_from_slice(&local.to_le_bytes());
            put_drawop(op, b);
            6
        }
        Message::Ack { local, global } => {
            b.extend_from_slice(&local.to_le_bytes());
            b.extend_from_slice(&global.to_le_bytes());
            7
        }
        Message::Refused { local, reason } => {
            b.extend_from_slice(&local.to_le_bytes());
            b.extend_from_slice(reason);
            8
        }
        Message::Apply {
            global,
            peer,
            local,
            op,
        } => {
            b.extend_from_slice(&global.to_le_bytes());
            b.push(*peer);
            b.extend_from_slice(&local.to_le_bytes());
            put_drawop(op, b);
            9
        }
        Message::PeerJoined { peer, name } => {
            b.push(*peer);
            b.extend_from_slice(name);
            10
        }
        Message::PeerLeft { peer, reason } => {
            b.push(*peer);
            b.extend_from_slice(reason);
            11
        }
        Message::Bye => 12,
        Message::Presence { peer, presence: p } => {
            b.push(*peer);
            b.push(p.at.is_some().into());
            let (x, y) = p.at.unwrap_or_default();
            for n in [x, y] { b.extend_from_slice(&n.to_le_bytes()); }
            b.extend_from_slice(&[p.tool, p.width, p.style]);
            b.extend_from_slice(&p.color);
            b.push(p.texture);
            put_points(&p.points, b);
            13
        }
        Message::Seen { peer } => {
            b.push(*peer);
            14
        }
    }
}
struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}
impl<'a> Reader<'a> {
    fn array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let end = self.pos.checked_add(N).ok_or(DecodeError::BadLength)?;
        let bytes = self
            .bytes
            .get(self.pos..end)
            .ok_or(DecodeError::BadLength)?;
        self.pos = end;
        bytes.try_into().map_err(|_| DecodeError::BadLength)
    }
    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.array::<1>()?[0])
    }
    fn rest(&mut self) -> &'a [u8] {
        let rest = &self.bytes[self.pos..];
        self.pos = self.bytes.len();
        rest
    }
}
fn get_drawop(tag: u8, r: &mut Reader<'_>) -> Result<DrawOp, DecodeError> {
    Ok(match tag {
        1 => DrawOp::Pencil {
            x0: i16::from_le_bytes(r.array()?),
            y0: i16::from_le_bytes(r.array()?),
            x1: i16::from_le_bytes(r.array()?),
            y1: i16::from_le_bytes(r.array()?),
            color: r.array()?,
        },
        2 => DrawOp::Brush {
            x0: i16::from_le_bytes(r.array()?),
            y0: i16::from_le_bytes(r.array()?),
            x1: i16::from_le_bytes(r.array()?),
            y1: i16::from_le_bytes(r.array()?),
            width: r.u8()?,
            color: r.array()?,
        },
        3 => DrawOp::Eraser {
            x0: i16::from_le_bytes(r.array()?),
            y0: i16::from_le_bytes(r.array()?),
            x1: i16::from_le_bytes(r.array()?),
            y1: i16::from_le_bytes(r.array()?),
            width: r.u8()?,
        },
        4 => DrawOp::Line {
            x0: i16::from_le_bytes(r.array()?),
            y0: i16::from_le_bytes(r.array()?),
            x1: i16::from_le_bytes(r.array()?),
            y1: i16::from_le_bytes(r.array()?),
            color: r.array()?,
        },
        5 => DrawOp::Rectangle {
            x: i16::from_le_bytes(r.array()?),
            y: i16::from_le_bytes(r.array()?),
            width: i16::from_le_bytes(r.array()?),
            height: i16::from_le_bytes(r.array()?),
            color: r.array()?,
        },
        6 => DrawOp::Circle {
            x: i16::from_le_bytes(r.array()?),
            y: i16::from_le_bytes(r.array()?),
            radius: i16::from_le_bytes(r.array()?),
            color: r.array()?,
        },
        7 => DrawOp::Fill {
            x: i16::from_le_bytes(r.array()?),
            y: i16::from_le_bytes(r.array()?),
            color: r.array()?,
        },
        8 => DrawOp::Clear,
        9 => DrawOp::Undo,
        10 => DrawOp::StrokeSegment {
            gesture: u32::from_le_bytes(r.array()?), tool: r.u8()?,
            x0: i16::from_le_bytes(r.array()?), y0: i16::from_le_bytes(r.array()?),
            x1: i16::from_le_bytes(r.array()?), y1: i16::from_le_bytes(r.array()?),
            width: r.u8()?, color: r.array()?,
        },
        11 => DrawOp::Textured {
            gesture: u32::from_le_bytes(r.array()?), tool: r.u8()?, width: r.u8()?, texture: texture(r)?, color: r.array()?,
            x0: i16::from_le_bytes(r.array()?), y0: i16::from_le_bytes(r.array()?),
            x1: i16::from_le_bytes(r.array()?), y1: i16::from_le_bytes(r.array()?),
        },
        12 => {
            let (gesture, texture, color) = (u32::from_le_bytes(r.array()?), texture(r)?, r.array()?);
            let (x, y) = (i16::from_le_bytes(r.array()?), i16::from_le_bytes(r.array()?));
            let (width, height) = (u16::from_le_bytes(r.array()?), u16::from_le_bytes(r.array()?));
            let coverage = r.rest();
            if !crate::coverage::fits(coverage, width, height) {
                return Err(DecodeError::BadValue);
            }
            DrawOp::Letters { gesture, texture, color, x, y, width, height, coverage: coverage.into() }
        }
        13 => DrawOp::Shape {
            tool: r.u8()?, width: r.u8()?, style: r.u8()?, texture: texture(r)?, color: r.array()?,
            points: get_points(r, MAX_CORNERS)?,
        },
        _ => return Err(DecodeError::UnknownType(tag)),
    })
}
/// At most `most` points, after how many there are.
fn get_points(r: &mut Reader<'_>, most: usize) -> Result<Vec<(i16, i16)>, DecodeError> {
    let count = usize::from(u16::from_le_bytes(r.array()?));
    if count > most {
        return Err(DecodeError::BadValue);
    }
    let mut points = Vec::with_capacity(count);
    for _ in 0..count {
        points.push((i16::from_le_bytes(r.array()?), i16::from_le_bytes(r.array()?)));
    }
    Ok(points)
}
fn texture(r: &mut Reader<'_>) -> Result<u8, DecodeError> {
    Some(r.u8()?).filter(|&n| n < TEXTURES).ok_or(DecodeError::BadValue)
}
fn get_presence(r: &mut Reader<'_>) -> Result<Presence, DecodeError> {
    let here = r.u8()?;
    let at = (i16::from_le_bytes(r.array()?), i16::from_le_bytes(r.array()?));
    if here > 1 {
        return Err(DecodeError::BadValue);
    }
    let (tool, width, style, color, texture) = (r.u8()?, r.u8()?, r.u8()?, r.array()?, texture(r)?);
    let points = get_points(r, MAX_POINTS)?;
    Ok(Presence { at: (here == 1).then_some(at), tool, width, style, color, texture, points })
}
fn get_message(tag: u8, r: &mut Reader<'_>) -> Result<Message, DecodeError> {
    Ok(match tag {
        1 => Message::Hello {
            version: u16::from_le_bytes(r.array()?),
            name: r.rest().to_vec(),
        },
        2 => Message::Welcome {
            peer: r.u8()?,
            width: u16::from_le_bytes(r.array()?),
            height: u16::from_le_bytes(r.array()?),
        },
        3 => Message::JoinRefused {
            reason: r.rest().to_vec(),
        },
        4 => Message::SyncChunk {
            offset: u32::from_le_bytes(r.array()?),
            data: r.rest().to_vec(),
        },
        5 => Message::SyncEnd,
        6 => Message::Op {
            local: u32::from_le_bytes(r.array()?),
            op: {
                let tag = r.u8()?;
                get_drawop(tag, r)?
            },
        },
        7 => Message::Ack {
            local: u32::from_le_bytes(r.array()?),
            global: u64::from_le_bytes(r.array()?),
        },
        8 => Message::Refused {
            local: u32::from_le_bytes(r.array()?),
            reason: r.rest().to_vec(),
        },
        9 => Message::Apply {
            global: u64::from_le_bytes(r.array()?),
            peer: r.u8()?,
            local: u32::from_le_bytes(r.array()?),
            op: {
                let tag = r.u8()?;
                get_drawop(tag, r)?
            },
        },
        10 => Message::PeerJoined {
            peer: r.u8()?,
            name: r.rest().to_vec(),
        },
        11 => Message::PeerLeft {
            peer: r.u8()?,
            reason: r.rest().to_vec(),
        },
        12 => Message::Bye,
        13 => Message::Presence {
            peer: r.u8()?,
            presence: get_presence(r)?,
        },
        14 => Message::Seen { peer: r.u8()? },
        _ => return Err(DecodeError::UnknownType(tag)),
    })
}

/// Encode a message, rejecting payloads that cannot fit in the wire length.
pub fn encode(message: &Message) -> Result<Vec<u8>, EncodeError> {
    let mut payload = Vec::new();
    let tag = put_message(message, &mut payload);
    let len = u16::try_from(payload.len()).map_err(|_| EncodeError)?;
    let mut frame = Vec::with_capacity(payload.len() + 4);
    frame.extend_from_slice(&[0xbc, tag]);
    frame.extend_from_slice(&len.to_le_bytes());
    frame.extend_from_slice(&payload);
    Ok(frame)
}
/// Decode one frame and return the number of bytes consumed, or wait for more input.
pub fn decode(bytes: &[u8]) -> Result<Option<(Message, usize)>, DecodeError> {
    if bytes.is_empty() {
        return Ok(None);
    }
    if bytes[0] != 0xbc {
        return Err(DecodeError::BadMagic);
    }
    if bytes.len() < 4 {
        return Ok(None);
    }
    let tag = bytes[1];
    if !(1..=14).contains(&tag) {
        return Err(DecodeError::UnknownType(tag));
    }
    let len = u16::from_le_bytes([bytes[2], bytes[3]]) as usize;
    let end = 4 + len;
    if bytes.len() < end {
        return Ok(None);
    }
    let mut r = Reader {
        bytes: &bytes[4..end],
        pos: 0,
    };
    let message = get_message(tag, &mut r)?;
    if r.pos != len {
        return Err(DecodeError::BadLength);
    }
    Ok(Some((message, end)))
}
