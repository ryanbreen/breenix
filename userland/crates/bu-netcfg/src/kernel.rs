//! Questions to the kernel over netlink(7), and their answers: live, or from
//! a transcript in the fixture root. Attribute numbers belong to the callers.
use super::*;
pub use bu_sys::netcfg::Netlink;
use std::{path::PathBuf, sync::OnceLock};

const NLMSG_NOOP: u16 = 1;
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const HEADER: usize = 16;
/// Flags of a netlink(7) request.
pub const DUMP: u16 = 0x300;
pub const ACK: u16 = 0x4;
const ECHO: u16 = 0x8;
pub const REPLACE: u16 = 0x100;
pub const EXCLUSIVE: u16 = 0x200;
pub const CREATE: u16 = 0x400;
pub const APPEND: u16 = 0x800;
const NESTED: u16 = 0x8000;
const DUMP_INTERRUPTED: u16 = 0x10;

/// One netlink(7) request: a header, a family header, and attributes.
#[derive(Clone)]
pub struct Request(Vec<u8>);
impl Request {
    /// A request of `kind`. NLM_F_REQUEST is set here. A request that is not
    /// a dump asks for an acknowledgement, which ends its answer.
    pub fn new(kind: u16, flags: u16, family_header: &[u8]) -> Self {
        // No change has both flags of a dump: they are REPLACE and EXCLUSIVE.
        let ack = if flags & DUMP == DUMP { 0 } else { ACK };
        let mut b = vec![0; 4];
        b.extend(kind.to_ne_bytes());
        b.extend((flags | ack | 1).to_ne_bytes());
        b.extend(1u32.to_ne_bytes());
        b.extend(0u32.to_ne_bytes());
        b.extend(family_header);
        Self(b)
    }
    pub fn attr(&mut self, kind: u16, data: &[u8]) -> &mut Self {
        self.0.extend((data.len() as u16 + 4).to_ne_bytes());
        self.0.extend(kind.to_ne_bytes());
        self.0.extend(data);
        self.0.resize(self.0.len().next_multiple_of(4), 0);
        self
    }
    pub fn u32(&mut self, kind: u16, value: u32) -> &mut Self {
        self.attr(kind, &value.to_ne_bytes())
    }
    /// A name, with the NUL that ends it in the kernel.
    pub fn name(&mut self, kind: u16, text: &[u8]) -> &mut Self {
        self.attr(kind, &[text, b"\0"].concat())
    }
    /// An attribute that holds the attributes `inside` adds.
    pub fn nest(&mut self, kind: u16, flag: bool, inside: impl FnOnce(&mut Self)) -> &mut Self {
        let start = self.0.len();
        self.attr(kind | if flag { NESTED } else { 0 }, &[]);
        inside(self);
        let length = (self.0.len() - start) as u16;
        self.0[start..start + 2].copy_from_slice(&length.to_ne_bytes());
        self
    }
    /// Bytes that are not an attribute: a family header inside a nest.
    pub fn raw(&mut self, data: &[u8]) -> &mut Self {
        self.0.extend(data);
        self
    }
    /// Ask for a copy of what the kernel recorded (NLM_F_ECHO).
    pub fn echo(&mut self) {
        self.0[6] |= ECHO as u8;
    }
    /// The message a kernel would send with this content, for one that has
    /// no netlink(7) to send it.
    pub fn message(self) -> Message {
        let kind = u16::from_ne_bytes([self.0[4], self.0[5]]);
        Message {
            kind,
            body: self.0[HEADER..].to_vec(),
        }
    }
    /// The family header, for fields that depend on later arguments.
    pub fn header(&mut self) -> &mut [u8] {
        &mut self.0[HEADER..]
    }
    /// The finished bytes.
    fn bytes(mut self) -> Vec<u8> {
        let length = self.0.len() as u32;
        self.0[..4].copy_from_slice(&length.to_ne_bytes());
        self.0
    }
}

/// Whether a request only asks: rtnetlink(7) numbers each object's NEW, DEL,
/// GET, and SET from a multiple of four, and every request of sock_diag(7)
/// asks. Its number is that of rtnetlink's RTM_NEWADDR.
fn question(protocol: u32, request: &[u8]) -> bool {
    protocol == Netlink::SockDiag as u32 || u16::from_ne_bytes([request[4], request[5]]) & 3 == 2
}

/// One message of an answer.
pub struct Message {
    pub kind: u16,
    pub body: Vec<u8>,
}

/// The attributes after a message's family header, or inside a nest.
#[derive(Default)]
pub struct Attrs<'a>(pub Vec<(u16, &'a [u8])>);
impl<'a> Attrs<'a> {
    pub fn parse(mut data: &'a [u8]) -> Result<Self> {
        let mut list = vec![];
        while data.len() >= 4 {
            let length = u16::from_ne_bytes([data[0], data[1]]) as usize;
            let kind = u16::from_ne_bytes([data[2], data[3]]) & 0x3fff;
            list.push((kind, data.get(4..length).ok_or_else(invalid)?));
            data = &data[length.next_multiple_of(4).min(data.len())..];
        }
        Ok(Self(list))
    }
    pub fn get(&self, kind: u16) -> Option<&'a [u8]> {
        self.0.iter().find(|a| a.0 == kind).map(|a| a.1)
    }
    pub fn nest(&self, kind: u16) -> Result<Attrs<'a>> {
        self.get(kind).map_or(Ok(Attrs::default()), Attrs::parse)
    }
    pub fn u8(&self, kind: u16) -> Option<u8> {
        self.get(kind)?.first().copied()
    }
    pub fn u16(&self, kind: u16) -> Option<u16> {
        Some(u16::from_ne_bytes(
            self.get(kind)?.get(..2)?.try_into().ok()?,
        ))
    }
    pub fn u32(&self, kind: u16) -> Option<u32> {
        word(self.get(kind)?, 0)
    }
    /// A string, without the NUL that ends it.
    pub fn text(&self, kind: u16) -> Option<&'a [u8]> {
        let v = self.get(kind)?;
        Some(v.split(|&b| b == 0).next().unwrap_or_default())
    }
}
/// The 32-bit word at byte `at`, in host order.
pub fn word(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

/// The kernel's refusal: an errno, and its own words when it gave any.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KernelError {
    pub errno: i32,
    pub text: Option<Vec<u8>>,
    /// Whether it ended a dump.
    pub dump: bool,
}
impl KernelError {
    /// The lines the network commands print, and their status.
    pub fn refusal(&self) -> io::Error {
        let mut text = match &self.text {
            Some(text) => {
                let stop: &[u8] = if text.ends_with(b".") { b"" } else { b"." };
                [b"Error: ", &text[..], stop, b"\n"].concat()
            }
            None => format!("RTNETLINK answers: {}\n", strerror(self.errno)).into(),
        };
        if self.dump {
            text.extend(b"Dump terminated\n")
        }
        refuse(text, 2)
    }
}
/// Everything the kernel said to one request.
pub struct Answer {
    pub messages: Vec<Message>,
    pub error: Option<KernelError>,
}
impl Answer {
    pub fn parse(mut data: &[u8]) -> Result<Self> {
        let mut messages = vec![];
        while !data.is_empty() {
            let length = wire::length(data)?;
            let kind = u16::from_ne_bytes([data[4], data[5]]);
            let flags = u16::from_ne_bytes([data[6], data[7]]);
            let body = &data[HEADER..length];
            match kind {
                NLMSG_NOOP => (),
                NLMSG_ERROR | NLMSG_DONE => {
                    let code = word(body, 0).unwrap_or(0) as i32;
                    let error = match code {
                        0 => None,
                        -4095..=-1 => Some(KernelError {
                            errno: -code,
                            text: explanation(kind, flags, body)?,
                            dump: kind == NLMSG_DONE,
                        }),
                        // An older kernel ends a dump with its length.
                        _ if kind == NLMSG_DONE => None,
                        _ => return Err(invalid()),
                    };
                    return Ok(Self { messages, error });
                }
                _ => messages.push(Message {
                    kind,
                    body: body.to_vec(),
                }),
            }
            data = &data[length.next_multiple_of(4).min(data.len())..];
        }
        Err(invalid())
    }
    /// The messages, or the kernel's refusal in the reference's words.
    pub fn check(self) -> Result<Vec<Message>> {
        match self.error {
            None => Ok(self.messages),
            Some(e) => Err(e.refusal()),
        }
    }
}
/// The message attribute of an extended acknowledgement (netlink(7),
/// NETLINK_EXT_ACK), which follows the errno and what it returns of the
/// request: the header alone when the kernel capped it.
fn explanation(kind: u16, flags: u16, body: &[u8]) -> Result<Option<Vec<u8>>> {
    const CAPPED: u16 = 0x100;
    const TLVS: u16 = 0x200;
    if flags & TLVS == 0 {
        return Ok(None);
    }
    let request = if kind == NLMSG_DONE {
        0
    } else if flags & CAPPED != 0 {
        HEADER
    } else {
        word(body, 4).ok_or_else(invalid)? as usize
    };
    let at = 4 + request.next_multiple_of(4);
    let attrs = Attrs::parse(body.get(at..).ok_or_else(invalid)?)?;
    Ok(attrs.text(1).filter(|t| !t.is_empty()).map(Into::into))
}

/// strerror(3) as the reference's C library words Linux errors, on any host.
pub fn strerror(errno: i32) -> String {
    match errno {
        1 => "Operation not permitted",
        2 => "No such file or directory",
        3 => "No such process",
        6 => "No such device or address",
        7 => "Argument list too long",
        12 => "Cannot allocate memory",
        13 => "Permission denied",
        14 => "Bad address",
        16 => "Device or resource busy",
        17 => "File exists",
        19 => "No such device",
        22 => "Invalid argument",
        28 => "No space left on device",
        34 => "Numerical result out of range",
        75 => "Value too large for defined data type",
        90 => "Message too long",
        93 => "Protocol not supported",
        95 => "Operation not supported",
        97 => "Address family not supported by protocol",
        98 => "Address already in use",
        99 => "Cannot assign requested address",
        100 => "Network is down",
        101 => "Network is unreachable",
        105 => "No buffer space available",
        113 => "No route to host",
        114 => "Operation already in progress",
        n => return format!("Unknown error {n}"),
    }
    .into()
}

/// The exchanges in a fixture's `kernel` file: a line `> PROTOCOL HEX` for
/// each request, then a line `< HEX` for each message of its answer.
/// A line `= ID PATH` names a control group.
pub(crate) struct Transcript(Vec<Exchange>, Vec<(u64, String)>);
struct Exchange {
    protocol: u32,
    request: Vec<u8>,
    answer: Vec<u8>,
    used: bool,
}
impl Transcript {
    pub(crate) fn open(path: PathBuf) -> Result<Option<Self>> {
        // A dump of every link is large, so this file has its own limit.
        const LIMIT: u64 = 8 << 20;
        let mut data = vec![];
        match std::fs::File::open(path) {
            Ok(f) => f.take(LIMIT + 1).read_to_end(&mut data)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        if data.len() as u64 > LIMIT {
            return Err(io::Error::other("kernel transcript exceeds 8 MiB"));
        }
        let mut list: Vec<Exchange> = vec![];
        let mut groups = vec![];
        for line in lines(&data) {
            let f: Vec<_> = fields(line).collect();
            match f[..] {
                [b">", protocol, hex] => list.push(Exchange {
                    protocol: num(protocol)?,
                    request: bytes(hex)?,
                    answer: vec![],
                    used: false,
                }),
                [b"<", hex] => list
                    .last_mut()
                    .ok_or_else(invalid)?
                    .answer
                    .extend(bytes(hex)?),
                [b"=", id, path] => groups.push((
                    num(id)?,
                    String::from_utf8(path.into()).map_err(|_| invalid())?,
                )),
                _ => return Err(invalid()),
            }
        }
        Ok(Some(Self(list, groups)))
    }
    /// The recorded answer. A question may repeat: it takes its recorded
    /// answers in order, then the last one again. A change must be the next
    /// one recorded.
    fn answer(&mut self, protocol: u32, request: &[u8]) -> Result<Vec<u8>> {
        let ask = question(protocol, request);
        let same = |e: &Exchange| e.protocol == protocol && e.request == request;
        let at = if ask {
            self.0
                .iter()
                .position(|e| !e.used && same(e))
                .or_else(|| self.0.iter().rposition(same))
        } else {
            self.0
                .iter()
                .position(|e| !e.used && e.change())
                .filter(|&i| same(&self.0[i]))
        };
        let e = &mut self.0[at.ok_or_else(|| {
            io::Error::other(format!(
                "unexpected request to the kernel: {}",
                request_hex(request)
            ))
        })?];
        e.used = true;
        Ok(e.answer.clone())
    }
    /// Whether every recorded change was made.
    pub(crate) fn complete(&self) -> bool {
        self.0.iter().all(|e| e.used || !e.change())
    }
}
impl Exchange {
    fn change(&self) -> bool {
        self.request.len() >= HEADER && !question(self.protocol, &self.request)
    }
}
fn request_hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}
fn bytes(hex: &[u8]) -> Result<Vec<u8>> {
    let digit = |b: u8| (b as char).to_digit(16).ok_or_else(invalid);
    if hex.len() % 2 != 0 {
        return Err(invalid());
    }
    hex.chunks(2)
        .map(|p| Ok((digit(p[0])? * 16 + digit(p[1])?) as u8))
        .collect()
}

static RECORD: OnceLock<PathBuf> = OnceLock::new();
/// Append every exchange with the kernel to `path`, in the form a fixture's
/// `kernel` file takes. bcapture's helpers call this; no command does.
pub fn record(path: PathBuf) {
    let _ = RECORD.set(path);
}
/// Write one exchange, with each message on its own line and the port that
/// the kernel gave the socket left out.
fn write_exchange(path: &Path, protocol: Netlink, request: &[u8], mut answer: &[u8]) -> Result<()> {
    let mut text = format!("> {} {}\n", protocol as u32, request_hex(request));
    while !answer.is_empty() {
        let length = wire::length(answer)?;
        let end = length.next_multiple_of(4).min(answer.len());
        let mut message = answer[..end].to_vec();
        message[12..16].fill(0);
        text.push_str(&format!("< {}\n", request_hex(&message)));
        answer = &answer[end..];
    }
    append(path, &text)
}
fn append(path: &Path, text: &str) -> Result<()> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(text.as_bytes())
}
/// The directory at or below `at` with this inode.
fn group(at: &Path, id: u64) -> Option<PathBuf> {
    use std::os::unix::fs::{DirEntryExt, MetadataExt};
    if std::fs::metadata(at).ok()?.ino() == id {
        return Some(at.into());
    }
    let mut below = vec![at.to_path_buf()];
    while let Some(dir) = below.pop() {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                if e.ino() == id {
                    return Some(e.path());
                }
                below.push(e.path())
            }
        }
    }
    None
}

impl Net {
    /// Whether this kernel, or the fixture in its place, answers netlink(7).
    /// Breenix does not: the commands use its proc(5) tables and ioctls.
    pub fn netlink(&self) -> bool {
        match &self.replay {
            Some(r) => r.kernel.is_some(),
            None => cfg!(target_os = "linux"),
        }
    }
    /// The path of a control group, whose number is its directory's inode in
    /// the cgroup2 file system. cgroups(7).
    pub fn cgroup(&mut self, id: u64) -> Option<String> {
        if let Some(r) = &self.replay {
            let groups = &r.kernel.as_ref()?.1;
            return groups.iter().find(|g| g.0 == id).map(|g| g.1.clone());
        }
        let root = self.root.join("sys/fs/cgroup");
        let path = group(&root, id)?;
        let path = format!("/{}", path.strip_prefix(&root).ok()?.display());
        if let Some(record) = RECORD.get() {
            append(record, &format!("= {id} {path}\n")).ok()?;
        }
        Some(path)
    }
    /// Send one request and read its whole answer.
    pub fn ask(&mut self, protocol: Netlink, request: Request) -> Result<Answer> {
        let request = request.bytes();
        if let Some(r) = &mut self.replay {
            let transcript = r
                .kernel
                .as_mut()
                .ok_or_else(|| io::Error::other("the fixture has no kernel transcript"))?;
            return Answer::parse(&transcript.answer(protocol as u32, &request)?);
        }
        control::live()?;
        let mut tries = 0;
        let data = loop {
            let data = bu_sys::netcfg::netlink(protocol, &request)?;
            tries += 1;
            // The tables changed under the dump: read them again.
            if tries == 5 || !interrupted(&data) {
                break data;
            }
        };
        if let Some(path) = RECORD.get() {
            write_exchange(path, protocol, &request, &data)?;
        }
        Answer::parse(&data)
    }
}
fn interrupted(mut data: &[u8]) -> bool {
    while let Ok(length) = wire::length(data) {
        if u16::from_ne_bytes([data[6], data[7]]) & DUMP_INTERRUPTED != 0 {
            return true;
        }
        data = &data[length.next_multiple_of(4).min(data.len())..];
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(kind: u16, flags: u16, body: &[u8]) -> Vec<u8> {
        let mut r = Request::new(kind, 0, body).bytes();
        r[6..8].copy_from_slice(&flags.to_ne_bytes());
        r
    }

    #[test]
    fn a_refusal_carries_the_kernels_words() {
        // errno, the capped copy of the request's header, and attribute 1.
        let mut body = (-17i32).to_ne_bytes().to_vec();
        body.extend([0; 16]);
        body.extend(Request::new(0, 0, &[]).name(1, b"ipv4: Taken").0[16..].to_vec());
        let refused = Answer::parse(&message(2, 0x300, &body)).unwrap();
        let error = refused.error.clone().unwrap();
        assert_eq!(
            (error.errno, error.text.as_deref()),
            (17, Some(&b"ipv4: Taken"[..]))
        );
        assert_eq!(
            refused.check().err().unwrap().to_string(),
            "Error: ipv4: Taken."
        );
        let plain = Answer::parse(&message(2, 0x100, &body[..20])).unwrap();
        assert_eq!(
            plain.check().err().unwrap().to_string(),
            "RTNETLINK answers: File exists"
        );
    }

    #[test]
    fn a_transcript_repeats_questions_and_orders_changes() {
        let done = message(3, 0, &[0; 4]);
        let exchange = |kind: u16, flags: u16, id: u8| Exchange {
            protocol: 0,
            request: Request::new(kind, flags, &[id; 4]).bytes(),
            answer: [message(16, 0, &[id; 4]), done.clone()].concat(),
            used: false,
        };
        let list = vec![
            exchange(18, DUMP, 1),
            exchange(16, 0, 2),
            exchange(17, 0, 3),
        ];
        let mut t = Transcript(list, vec![]);
        let ask = Request::new(18, DUMP, &[1; 4]).bytes();
        for _ in 0..2 {
            let answer = Answer::parse(&t.answer(0, &ask).unwrap()).unwrap();
            assert_eq!(answer.messages[0].body, [1; 4]);
        }
        // Out of order, and to another protocol.
        assert!(t.answer(0, &Request::new(17, 0, &[3; 4]).bytes()).is_err());
        assert!(t.answer(4, &ask).is_err());
        assert!(!t.complete());
        t.answer(0, &Request::new(16, 0, &[2; 4]).bytes()).unwrap();
        t.answer(0, &Request::new(17, 0, &[3; 4]).bytes()).unwrap();
        assert!(t.complete());
    }

    #[test]
    fn a_new_address_is_a_change_and_a_socket_query_is_not() {
        // RTM_NEWADDR and SOCK_DIAG_BY_FAMILY have one number.
        let list = |protocol: Netlink| {
            let exchange = |id: u8| Exchange {
                protocol: protocol as u32,
                request: Request::new(20, 0, &[id; 4]).bytes(),
                answer: vec![id],
                used: false,
            };
            Transcript(vec![exchange(1), exchange(2)], vec![])
        };
        let ask = |id: u8| Request::new(20, 0, &[id; 4]).bytes();
        let route = Netlink::Route as u32;
        let mut t = list(Netlink::Route);
        assert!(!t.complete() && t.answer(route, &ask(2)).is_err());
        t.answer(route, &ask(1)).unwrap();
        assert!(!t.complete() && t.answer(route, &ask(1)).is_err());
        t.answer(route, &ask(2)).unwrap();
        assert!(t.complete());
        let mut t = list(Netlink::SockDiag);
        assert!(t.complete());
        for id in [2, 1, 2] {
            assert_eq!(t.answer(Netlink::SockDiag as u32, &ask(id)).unwrap(), [id]);
        }
    }

    #[test]
    fn damaged_answers_are_errors() {
        let whole = message(3, 0, &[0; 4]);
        for data in [
            &whole[..15],
            &whole[..18],
            &message(16, 0, &[0; 4])[..],
            b"",
        ] {
            assert!(Answer::parse(data).is_err());
        }
        assert!(Attrs::parse(&[9, 0, 1, 0, 0]).is_err());
        assert!(Attrs::parse(&[2, 0, 1, 0]).is_err());
    }
}
