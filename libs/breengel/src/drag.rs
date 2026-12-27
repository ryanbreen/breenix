//! Drags between windows, and the pointer's shape: what a window tells the compositor about the
//! pointer (`docs/gui/breengel.md` section 19.5).
//!
//! A window that has seen a press become a drag hands it over with [`start`]. From then on the
//! compositor owns the pointer: it draws the label, and the window under the pointer, which may
//! be the one that started it, hears `Event::DragOver`, `DragLeave`, and `DragDrop`. That window
//! reads what is dragged with [`read`], says with [`answer`] whether a release would take it, and
//! calls [`finish`] once a drop has done its work. The window that started the drag then hears
//! `Event::DragEnded`. Escape, a release where nothing takes it, and either window closing cancel
//! the drag. (claim-lint:ok: tests/bwm_drag.rs has a case for each.)
//!
//! The windows of a process share one connection to `/run/bwm/drag`. On the login screen bwm does
//! not listen there: `start` fails, and the app drags within its own window.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::Mutex;

use libbreenix::window::abi::{cursor_shape, limits};
use libbui::pointer::Shape;
use libbui::widget::file_browser::Kind;

/// Where the compositor listens.
pub const PATH: &str = "/run/bwm/drag";

const MAGIC: &[u8; 8] = b"BDRAG001";
const HEADER: usize = 24;
/// The most an offer may carry.
pub const MAX_DATA: usize = 1024 * 1024;
/// The longest name an offer may have, in bytes.
pub const MAX_NAME: usize = 1024;
/// The fixed part of an offer: its count, icon, and the lengths of its kind and name.
const OFFER: usize = 16;

/// What a drag offers the window it is dropped on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Offer {
    /// What the data is, for the window under the drag to know its own: "files" for paths, each
    /// ended by a NUL. At most 240 bytes.
    pub kind: String,
    /// The label's name for one item; for several it says how many.
    pub name: String,
    pub count: u32,
    /// The label's icon.
    pub icon: Option<Kind>,
    pub data: Vec<u8>,
}

/// What a release would do, from the window under the drag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// A release would cancel the drag.
    No,
    Move,
    /// The label shows a plus.
    Copy,
}

/// One request, as the compositor reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Reply: a status.
    Start(Offer),
    /// Reply: a status, and the data.
    Read,
    /// The answer for a drag at `at`, the point of the `DragOver` it answers.
    Answer { answer: Answer, at: (i32, i32) },
    Finish,
    /// A `cursor_shape` for the pointer over this window.
    Pointer(u32),
}

const KINDS: [Kind; 5] = [Kind::Folder, Kind::Image, Kind::Text, Kind::Program, Kind::Other];

impl Request {
    /// The request's bytes, from `window`.
    pub fn encode(&self, window: u64) -> Vec<u8> {
        let mut body = Vec::new();
        let op: u32 = match self {
            Request::Start(offer) => {
                let icon = offer.icon.and_then(|icon| KINDS.iter().position(|k| *k == icon)).map_or(0, |i| i as u32 + 1);
                for word in [offer.count, icon, offer.kind.len() as u32, offer.name.len() as u32] {
                    body.extend(word.to_le_bytes());
                }
                body.extend(offer.kind.as_bytes());
                body.extend(offer.name.as_bytes());
                body.extend(&offer.data);
                1
            }
            Request::Read => 2,
            Request::Answer { answer, at: (x, y) } => {
                body.extend((*answer as u32).to_le_bytes());
                body.extend(x.to_le_bytes());
                body.extend(y.to_le_bytes());
                3
            }
            Request::Finish => 4,
            Request::Pointer(shape) => {
                body.extend(shape.to_le_bytes());
                5
            }
        };
        let mut out = Vec::with_capacity(HEADER + body.len());
        out.extend(MAGIC);
        out.extend(op.to_le_bytes());
        out.extend((body.len() as u32).to_le_bytes());
        out.extend(window.to_le_bytes());
        out.extend(body);
        out
    }

    fn decode(op: u32, body: &[u8]) -> Option<Self> {
        let word = |at: usize| Some(u32::from_le_bytes(body.get(at..at + 4)?.try_into().ok()?));
        let one = || word(0).filter(|_| body.len() == 4);
        match op {
            1 => {
                let (kind, name) = (word(8)? as usize, word(12)? as usize);
                if kind == 0 || kind > limits::EVENT_TEXT || name > MAX_NAME { return None; }
                let rest = body.get(OFFER..)?;
                let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).ok();
                Some(Request::Start(Offer {
                    kind: text(rest.get(..kind)?)?,
                    name: text(rest.get(kind..kind + name)?)?,
                    count: word(0)?,
                    icon: (word(4)? as usize).checked_sub(1).and_then(|i| KINDS.get(i).copied()),
                    data: rest[kind + name..].to_vec(),
                }))
            }
            2 if body.is_empty() => Some(Request::Read),
            3 if body.len() == 12 => {
                let answer = match word(0)? {
                    0 => Answer::No,
                    1 => Answer::Move,
                    2 => Answer::Copy,
                    _ => return None,
                };
                Some(Request::Answer { answer, at: (word(4)? as i32, word(8)? as i32) })
            }
            4 if body.is_empty() => Some(Request::Finish),
            5 => one().map(Request::Pointer),
            _ => None,
        }
    }
}

/// What has arrived on one connection. Requests come one after another.
#[derive(Default)]
pub struct Requests(Vec<u8>);

/// Bytes that are no request: the compositor closes the connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Malformed;

impl Requests {
    pub fn push(&mut self, bytes: &[u8]) {
        self.0.extend(bytes);
    }

    /// The next whole request, with the window it speaks for.
    pub fn next(&mut self) -> Result<Option<(u64, Request)>, Malformed> {
        let Some(header) = self.0.get(..HEADER) else { return Ok(None) };
        let word = |at: usize| u32::from_le_bytes(header[at..at + 4].try_into().unwrap());
        let (op, len) = (word(8), word(12) as usize);
        let window = u64::from_le_bytes(header[16..24].try_into().unwrap());
        if &header[..8] != MAGIC || len > OFFER + limits::EVENT_TEXT + MAX_NAME + MAX_DATA { return Err(Malformed); }
        let Some(body) = self.0.get(HEADER..HEADER + len) else { return Ok(None) };
        let request = Request::decode(op, body).ok_or(Malformed)?;
        self.0.drain(..HEADER + len);
        Ok(Some((window, request)))
    }
}

/// The compositor's reply to `Start` and `Read`: 0 and the data, or refused.
pub fn reply(result: Option<&[u8]>) -> Vec<u8> {
    let data = result.unwrap_or_default();
    let mut out = Vec::with_capacity(8 + data.len());
    out.extend(u32::from(result.is_none()).to_le_bytes());
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(data);
    out
}

/// This process's connection, opened by the first request and again after the compositor restarts.
static LINE: Mutex<Option<UnixStream>> = Mutex::new(None);

fn send(window: u64, request: &Request) -> io::Result<Vec<u8>> {
    let bytes = request.encode(window);
    let replies = matches!(request, Request::Start(_) | Request::Read);
    let ask = |line: &mut UnixStream| -> io::Result<Vec<u8>> {
        line.write_all(&bytes)?;
        if !replies { return Ok(Vec::new()); }
        let mut head = [0; 8];
        line.read_exact(&mut head)?;
        let word = |at: usize| u32::from_le_bytes(head[at..at + 4].try_into().unwrap());
        if word(0) != 0 { return Err(io::ErrorKind::PermissionDenied.into()); }
        let len = word(4) as usize;
        if len > MAX_DATA { return Err(io::ErrorKind::InvalidData.into()); }
        let mut data = vec![0; len];
        line.read_exact(&mut data)?;
        Ok(data)
    };
    let mut line = LINE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(open) = line.as_mut() {
        match ask(open) {
            Err(e) if e.kind() != io::ErrorKind::PermissionDenied => *line = None,
            answered => return answered,
        }
    }
    let answered = ask(line.insert(UnixStream::connect(PATH)?));
    if answered.as_ref().is_err_and(|e| e.kind() != io::ErrorKind::PermissionDenied) { *line = None; }
    answered
}

/// Hand the drag under way in `window` to the compositor. It refuses once the button is up, and
/// then the window's own drag goes on as it was.
pub fn start(window: u64, offer: Offer) -> io::Result<()> {
    if offer.kind.is_empty() || offer.kind.len() > limits::EVENT_TEXT || offer.name.len() > MAX_NAME || offer.data.len() > MAX_DATA {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    send(window, &Request::Start(offer)).map(|_| ())
}

/// The data of the drag over `window`, or dropped on it and not finished.
pub fn read(window: u64) -> io::Result<Vec<u8>> {
    send(window, &Request::Read)
}

/// What a release would do at `at` in `window`, the point its `DragOver` gave. A window answers
/// each one: a `No` counts only where it was said. A drag nobody answers is not dropped.
pub fn answer(window: u64, answer: Answer, at: (i32, i32)) -> io::Result<()> {
    send(window, &Request::Answer { answer, at }).map(|_| ())
}

/// The last drop on `window` has done its work, or had no work to do.
pub fn finish(window: u64) -> io::Result<()> {
    send(window, &Request::Finish).map(|_| ())
}

/// The pointer's shape over `window`, until it says otherwise.
pub fn pointer(window: u64, shape: Shape) -> io::Result<()> {
    let shape = match shape {
        Shape::Arrow => cursor_shape::ARROW,
        Shape::Text => cursor_shape::TEXT,
        Shape::Hand => cursor_shape::HAND,
        Shape::ResizeColumns => cursor_shape::RESIZE_EW,
        Shape::ResizeRows => cursor_shape::RESIZE_NS,
        Shape::ResizeFalling => cursor_shape::RESIZE_NWSE,
        Shape::ResizeRising => cursor_shape::RESIZE_NESW,
        Shape::Hidden => cursor_shape::HIDDEN,
    };
    send(window, &Request::Pointer(shape)).map(|_| ())
}
