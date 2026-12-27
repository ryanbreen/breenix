//! DNS messages (RFC 1035): the question for a host's addresses, and what a
//! server answers. Pure code, with no socket and no clock.

use core::net::{IpAddr, Ipv4Addr};

use super::{DnsError, DNS_BUF_SIZE, MAX_HOSTNAME_LEN};

/// Record types: an IPv4 address, another name, and an IPv6 address (RFC 3596).
pub const TYPE_A: u16 = 1;
pub const TYPE_CNAME: u16 = 5;
pub const TYPE_AAAA: u16 = 28;
/// The Internet class.
pub const CLASS_IN: u16 = 1;
/// The records read of one reply, and so the most addresses of one kind.
pub const MAX_ANSWERS: usize = 32;

const HEADER: usize = 12;
const RESPONSE: u16 = 0x8000;
/// The reply did not fit in the datagram.
const TRUNCATED: u16 = 0x0200;
/// The operation, which is a plain question here.
const OPCODE: u16 = 0x7800;

/// The kinds of addresses a lookup asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Families {
    pub v4: bool,
    pub v6: bool,
}

impl Families {
    pub const V4: Self = Self { v4: true, v6: false };
    pub const V6: Self = Self { v4: false, v6: true };
    pub const BOTH: Self = Self { v4: true, v6: true };

    pub fn takes(self, addr: &IpAddr) -> bool {
        if addr.is_ipv4() { self.v4 } else { self.v6 }
    }
}

/// One address of a name, and for how many seconds it may be kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DnsResult {
    pub addr: IpAddr,
    pub ttl: u32,
}

const NOTHING: DnsResult = DnsResult { addr: IpAddr::V4(Ipv4Addr::UNSPECIFIED), ttl: 0 };

/// The addresses of a name, and its canonical name.
#[derive(Clone, Copy)]
pub struct DnsLookup {
    pub answers: [DnsResult; 2 * MAX_ANSWERS],
    pub len: usize,
    pub canonical: [u8; 256],
    pub canonical_len: usize,
}

impl DnsLookup {
    pub fn addresses(&self) -> &[DnsResult] {
        &self.answers[..self.len]
    }

    /// Keep the addresses that `wanted` takes.
    pub(super) fn retain(&mut self, wanted: impl Fn(&IpAddr) -> bool) {
        let mut kept = 0;
        for at in 0..self.len {
            if wanted(&self.answers[at].addr) {
                self.answers[kept] = self.answers[at];
                kept += 1;
            }
        }
        self.len = kept;
    }

    fn add(&mut self, answer: DnsResult) {
        if let Some(free) = self.answers.get_mut(self.len) {
            *free = answer;
            self.len += 1;
        }
    }
}

/// Write `hostname` as labels. Returns how many bytes that took, or 0 if it is
/// no name or does not fit.
pub(super) fn encode_hostname(hostname: &str, buf: &mut [u8]) -> usize {
    if hostname.is_empty() || hostname.len() > MAX_HOSTNAME_LEN {
        return 0;
    }
    let mut pos = 0;
    for label in hostname.split('.') {
        let len = label.len();
        if len == 0 || len > 63 || pos + 1 + len >= buf.len() {
            return 0;
        }
        buf[pos] = len as u8;
        pos += 1;
        buf[pos..pos + len].copy_from_slice(label.as_bytes());
        pos += len;
    }
    buf[pos] = 0;
    pos + 1
}

/// Write the question for the records of `kind` that `hostname` has. Returns
/// how many bytes that took, or 0 if it does not fit.
pub(super) fn encode_question(hostname: &str, kind: u16, id: u16, buf: &mut [u8]) -> usize {
    if buf.len() < DNS_BUF_SIZE {
        return 0;
    }
    buf[..HEADER].fill(0);
    buf[..2].copy_from_slice(&id.to_be_bytes());
    // Recursion is desired, and there is one question.
    buf[2] = 1;
    buf[5] = 1;
    let end = HEADER + match encode_hostname(hostname, &mut buf[HEADER..DNS_BUF_SIZE - 4]) {
        0 => return 0,
        len => len,
    };
    buf[end..end + 2].copy_from_slice(&kind.to_be_bytes());
    buf[end + 2..end + 4].copy_from_slice(&CLASS_IN.to_be_bytes());
    end + 4
}

/// The question for the IPv4 addresses of `hostname`. Returns how many bytes of
/// `buf` it took, or 0 on error.
pub fn encode_query(hostname: &str, id: u16, buf: &mut [u8]) -> usize {
    encode_question(hostname, TYPE_A, id, buf)
}

/// The name at `pos`, its length, and where it ends. A compression pointer goes
/// back only, and hops are bounded.
fn decode_name(buf: &[u8], mut pos: usize) -> Option<([u8; 256], usize, usize)> {
    let mut name = [0; 256];
    let mut used = 0;
    let mut end = None;
    for _ in 0..128 {
        let n = *buf.get(pos)? as usize;
        if n == 0 {
            return Some((name, used, end.unwrap_or(pos + 1)));
        }
        if n & 0xc0 == 0xc0 {
            let target = ((n & 0x3f) << 8) | *buf.get(pos + 1)? as usize;
            if target >= pos {
                return None;
            }
            end.get_or_insert(pos + 2);
            pos = target;
            continue;
        }
        if n > 63 {
            return None;
        }
        if used != 0 {
            name[used] = b'.';
            used += 1;
        }
        if used + n > 255 {
            return None;
        }
        name[used..used + n].copy_from_slice(buf.get(pos + 1..pos + 1 + n)?);
        used += n;
        pos += n + 1;
    }
    None
}

fn word(buf: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*buf.get(at)?, *buf.get(at + 1)?]))
}

/// A record of the answer section, as places in the message.
#[derive(Clone, Copy, Default)]
struct Record {
    owner: usize,
    kind: u16,
    ttl: u32,
    data: usize,
    size: usize,
}

/// The record at `at`, and where the next one is.
fn record(buf: &[u8], at: usize) -> Option<(Record, usize)> {
    let (_, _, next) = decode_name(buf, at)?;
    let (kind, class) = (word(buf, next)?, word(buf, next + 2)?);
    let ttl = u32::from(word(buf, next + 4)?) << 16 | u32::from(word(buf, next + 6)?);
    let (data, size) = (next + 10, usize::from(word(buf, next + 8)?));
    buf.get(data..data + size)?;
    // Another class's record is nobody's here.
    let kind = if class == CLASS_IN { kind } else { 0 };
    if kind == TYPE_CNAME && decode_name(buf, data)?.2 != data + size {
        return None;
    }
    Some((Record { owner: at, kind, ttl, data, size }, data + size))
}

/// What `buf` answers to the question with `id` for `hostname`'s records of
/// `kind`, or None if it is no answer to that.
fn read(buf: &[u8], id: u16, kind: u16, hostname: &str) -> Option<Result<DnsLookup, DnsError>> {
    let flags = word(buf, 2)?;
    let ours = word(buf, 0)? == id && flags & (RESPONSE | OPCODE) == RESPONSE && word(buf, 4)? == 1;
    let (question, question_len, mut at) = decode_name(buf, HEADER)?;
    if !ours
        || !question[..question_len].eq_ignore_ascii_case(hostname.as_bytes())
        || (word(buf, at)?, word(buf, at + 2)?) != (kind, CLASS_IN)
    {
        return None;
    }
    at += 4;
    let code = (flags & 0xf) as u8;
    if code != 0 {
        return Some(Err(DnsError::ServerError(code)));
    }
    // What did fit is not to be used (RFC 2181 section 9).
    if flags & TRUNCATED != 0 {
        return Some(Err(DnsError::Truncated));
    }
    let count = usize::from(word(buf, 6)?);
    if count > MAX_ANSWERS {
        return Some(Err(DnsError::ParseError));
    }
    let mut records = [Record::default(); MAX_ANSWERS];
    for slot in &mut records[..count] {
        (*slot, at) = record(buf, at)?;
    }
    let records = &records[..count];
    // Only the records of the name's own chain of aliases count.
    let (mut canonical, mut canonical_len) = (question, question_len);
    let owned = |record: &Record, name: &[u8]| {
        decode_name(buf, record.owner).is_some_and(|(owner, len, _)| owner[..len].eq_ignore_ascii_case(name))
    };
    for hop in 0..=MAX_ANSWERS {
        let alias = |record: &&Record| record.kind == TYPE_CNAME && owned(record, &canonical[..canonical_len]);
        let Some(alias) = records.iter().find(alias) else { break };
        if hop == MAX_ANSWERS {
            return None;
        }
        (canonical, canonical_len, _) = decode_name(buf, alias.data)?;
    }
    let mut lookup = DnsLookup { answers: [NOTHING; 2 * MAX_ANSWERS], len: 0, canonical, canonical_len };
    for record in records.iter().filter(|record| record.kind == kind) {
        let data = &buf[record.data..record.data + record.size];
        let addr = match kind {
            TYPE_A => <[u8; 4]>::try_from(data).map(IpAddr::from),
            _ => <[u8; 16]>::try_from(data).map(IpAddr::from),
        };
        if let Ok(addr) = addr {
            if owned(record, &canonical[..canonical_len]) {
                lookup.add(DnsResult { addr, ttl: record.ttl });
            }
        }
    }
    Some(if lookup.len == 0 { Err(DnsError::NoAddress) } else { Ok(lookup) })
}

/// The questions about one name that one server gets at the same time, and
/// what it answered.
pub(super) struct Questions<'a> {
    hostname: &'a str,
    list: [Option<Question>; 2],
}

struct Question {
    kind: u16,
    id: u16,
    answer: Option<Result<DnsLookup, DnsError>>,
}

impl<'a> Questions<'a> {
    /// `ids` tell the answers apart.
    pub fn new(hostname: &'a str, families: Families, ids: [u16; 2]) -> Self {
        let ask = |wanted: bool, kind, id| wanted.then_some(Question { kind, id, answer: None });
        // Two answers with one number could not be told apart by it.
        let second = if ids[0] == ids[1] { !ids[1] } else { ids[1] };
        Self { hostname, list: [ask(families.v4, TYPE_A, ids[0]), ask(families.v6, TYPE_AAAA, second)] }
    }

    /// Write the `at`th message that still has no answer. Returns its length.
    pub fn open(&self, at: usize, buf: &mut [u8]) -> Option<usize> {
        let mut open = self.list.iter().flatten().filter(|question| question.answer.is_none());
        open.nth(at).map(|question| encode_question(self.hostname, question.kind, question.id, buf))
    }

    /// Take in `message`, which came from the server. True once there is
    /// nothing more to wait for: a name that does not exist has no records of
    /// the other kind either (RFC 8020).
    pub fn take(&mut self, message: &[u8]) -> bool {
        for question in self.list.iter_mut().flatten().filter(|question| question.answer.is_none()) {
            if let Some(answer) = read(message, question.id, question.kind, self.hostname) {
                question.answer = Some(answer);
                break;
            }
        }
        let answers = || self.list.iter().flatten().map(|question| &question.answer);
        answers().all(Option::is_some) || answers().any(|answer| matches!(answer, Some(Err(DnsError::ServerError(3)))))
    }

    /// Whether the name has addresses of one kind at least, which came or did
    /// not fit.
    pub fn found(&self) -> bool {
        let answers = self.list.iter().flatten().map(|question| &question.answer);
        answers.flatten().any(|answer| matches!(answer, Ok(_) | Err(DnsError::Truncated)))
    }

    /// Open the `at`th question again if its answer did not fit, and write its
    /// message. Returns the length.
    pub fn reopen(&mut self, at: usize, buf: &mut [u8]) -> Option<usize> {
        let question = self.list[at].as_mut()?;
        if !matches!(question.answer, Some(Err(DnsError::Truncated))) {
            return None;
        }
        question.answer = None;
        Some(encode_question(self.hostname, question.kind, question.id, buf))
    }

    /// The answer of it all: the addresses that came, or else why there are
    /// none.
    pub fn finish(self) -> Result<DnsLookup, DnsError> {
        let mut found: Option<DnsLookup> = None;
        let mut failure = None;
        let mut silent = false;
        for question in self.list.into_iter().flatten() {
            match (question.answer, &mut found) {
                (Some(Ok(more)), Some(found)) => more.addresses().iter().for_each(|answer| found.add(*answer)),
                (Some(Ok(more)), none) => *none = Some(more),
                // That there is no such name says the most, and that there is
                // no such address the least: the server can fail for the other.
                (Some(Err(error)), _) => match (failure, error) {
                    (Some(DnsError::ServerError(3)), _) => {}
                    (Some(_), DnsError::NoAddress) => {}
                    _ => failure = Some(error),
                },
                (None, _) => silent = true,
            }
        }
        match (found, failure) {
            (Some(found), _) => Ok(found),
            (None, Some(error)) if !silent || error == DnsError::ServerError(3) => Err(error),
            _ => Err(DnsError::Timeout),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALIAS: &str = "alias.test";

    /// The answer to the question with `id` for `kind`: `alias.test` is
    /// `target.test`, which has `addresses`.
    fn reply(kind: u16, id: u16, addresses: &[IpAddr]) -> Vec<u8> {
        let mut packet = [0; DNS_BUF_SIZE];
        let mut n = encode_question(ALIAS, kind, id, &mut packet);
        packet[2..4].copy_from_slice(&0x8180u16.to_be_bytes());
        packet[7] = addresses.len() as u8 + 1;
        packet[n..n + 12].copy_from_slice(&[0xc0, 12, 0, 5, 0, 1, 0, 0, 0, 60, 0, 13]);
        n += 12;
        let target = n as u8;
        n += encode_hostname("target.test", &mut packet[n..]);
        for addr in addresses {
            let data = match addr {
                IpAddr::V4(addr) => addr.octets().to_vec(),
                IpAddr::V6(addr) => addr.octets().to_vec(),
            };
            let head = [0xc0, target, 0, kind as u8, 0, 1, 0, 0, 0, 60, 0, data.len() as u8];
            packet[n..n + 12].copy_from_slice(&head);
            packet[n + 12..n + 12 + data.len()].copy_from_slice(&data);
            n += 12 + data.len();
        }
        packet[..n].to_vec()
    }

    fn ips(list: &[&str]) -> Vec<IpAddr> {
        list.iter().map(|text| text.parse().unwrap()).collect()
    }

    fn addresses(lookup: &DnsLookup) -> Vec<IpAddr> {
        lookup.addresses().iter().map(|answer| answer.addr).collect()
    }

    #[test]
    fn an_answer_is_the_one_to_the_question_and_of_its_chain_of_names() {
        let two = ips(&["192.0.2.1", "192.0.2.2"]);
        let packet = reply(TYPE_A, 0x1234, &two);
        assert!(read(&packet, 0x5678, TYPE_A, ALIAS).is_none());
        assert!(read(&packet, 0x1234, TYPE_AAAA, ALIAS).is_none());
        assert!(read(&packet, 0x1234, TYPE_A, "other.test").is_none());
        let found = read(&packet, 0x1234, TYPE_A, ALIAS).unwrap().unwrap();
        assert_eq!(&found.canonical[..found.canonical_len], b"target.test");
        assert_eq!((addresses(&found), found.answers[0].ttl), (two, 60));
        // Both addresses become those of alias.test, which has only the alias.
        let mut packet = packet;
        let first = packet.len() - 32;
        (packet[first + 1], packet[first + 17]) = (12, 12);
        assert!(matches!(read(&packet, 0x1234, TYPE_A, ALIAS), Some(Err(DnsError::NoAddress))));
    }

    #[test]
    fn both_kinds_are_asked_for_at_once_and_put_together() {
        let (v4, v6) = (ips(&["192.0.2.1"]), ips(&["2001:db8::1", "2001:db8::2"]));
        let mut asked = Questions::new(ALIAS, Families::BOTH, [7, 7]);
        let mut buf = [0; DNS_BUF_SIZE];
        assert!(asked.open(0, &mut buf).is_some() && asked.open(1, &mut buf).is_some());
        assert!(asked.open(2, &mut buf).is_none());
        assert!(!asked.take(&reply(TYPE_AAAA, !7, &v6)));
        // One is left, and is asked again alone.
        assert!(asked.open(0, &mut buf).is_some() && asked.open(1, &mut buf).is_none());
        assert!(asked.take(&reply(TYPE_A, 7, &v4)));
        assert_eq!(addresses(&asked.finish().unwrap()), [v4.clone(), v6].concat());

        // A server that keeps silent about one of them does not hide the other.
        let mut asked = Questions::new(ALIAS, Families::BOTH, [7, 8]);
        assert!(!asked.take(&reply(TYPE_A, 7, &v4)));
        assert_eq!(addresses(&asked.finish().unwrap()), v4);

        // No such name settles both. No such address does not.
        let mut none = reply(TYPE_AAAA, 8, &[]);
        let mut asked = Questions::new(ALIAS, Families::BOTH, [7, 8]);
        assert!(!asked.take(&none));
        assert_eq!(asked.finish().err(), Some(DnsError::Timeout));
        none[3] = 0x83;
        let mut asked = Questions::new(ALIAS, Families::BOTH, [7, 8]);
        assert!(asked.take(&none));
        assert_eq!(asked.finish().err(), Some(DnsError::ServerError(3)));
    }

    /// RFC 2181 section 9: the addresses in an answer that did not fit do not
    /// count, and it is asked for again.
    #[test]
    fn an_answer_that_did_not_fit_is_asked_for_again() {
        let (v4, v6) = (ips(&["192.0.2.1"]), ips(&["2001:db8::1", "2001:db8::2"]));
        let mut asked = Questions::new(ALIAS, Families::BOTH, [7, 8]);
        let mut cut = reply(TYPE_AAAA, 8, &v6[..1]);
        cut[2] |= 2;
        assert!(!asked.found() && !asked.take(&cut));
        // There are some, and the other question is still open.
        let mut buf = [0; DNS_BUF_SIZE];
        assert!(asked.found() && asked.open(1, &mut buf).is_none());
        assert!(asked.take(&reply(TYPE_A, 7, &v4)));
        assert_eq!(asked.reopen(0, &mut buf), None);
        let len = asked.reopen(1, &mut buf).unwrap();
        let mut question = [0; DNS_BUF_SIZE];
        assert_eq!(len, encode_question(ALIAS, TYPE_AAAA, 8, &mut question));
        assert_eq!(buf[..len], question[..len]);
        assert!(asked.take(&reply(TYPE_AAAA, 8, &v6)));
        assert_eq!(addresses(&asked.finish().unwrap()), [v4, v6].concat());
        // Without another answer, that is what is wrong.
        let mut asked = Questions::new(ALIAS, Families::V6, [7, 8]);
        assert!(asked.take(&cut));
        assert_eq!(asked.finish().err(), Some(DnsError::Truncated));
    }

    #[test]
    fn cut_long_and_random_messages_are_read_within_their_bounds() {
        let many: Vec<IpAddr> = (1..=9).map(|n| format!("2001:db8::{n}").parse().unwrap()).collect();
        let whole = reply(TYPE_AAAA, 9, &many);
        for end in 0..whole.len() {
            assert!(read(&whole[..end], 9, TYPE_AAAA, ALIAS).is_none_or(|answer| answer.is_err()));
        }
        // A name that points to itself.
        let mut cycle = whole.clone();
        cycle[12..14].copy_from_slice(&[0xc0, 12]);
        assert!(read(&cycle, 9, TYPE_AAAA, ALIAS).is_none());
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..20_000 {
            let mut packet = whole.clone();
            for _ in 0..4 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let at = 12 + seed as usize % (packet.len() - 12);
                packet[at] = (seed >> 32) as u8;
            }
            let _ = read(&packet, 9, TYPE_AAAA, ALIAS);
        }
    }
}
