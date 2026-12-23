//! POSIX access control lists (acl(5)) for getfacl, setfacl, and chacl: the
//! entries, their stored form, their text forms, and the rules a valid ACL
//! keeps. bu-sys moves the stored form to and from a file.
//!
//! The stored form is the published layout that Linux and Breenix (PR #4422)
//! keep in `system.posix_acl_access` and `system.posix_acl_default`: a
//! little-endian version word of 2, then one record per entry of a 16-bit tag,
//! 16-bit permissions, and a 32-bit ID. The tags are the acl(5) types.
#![forbid(unsafe_code)]
use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;

pub const USER_OBJ: u16 = 0x01;
pub const USER: u16 = 0x02;
pub const GROUP_OBJ: u16 = 0x04;
pub const GROUP: u16 = 0x08;
pub const MASK: u16 = 0x10;
pub const OTHER: u16 = 0x20;
/// The ID of an entry that has no qualifier.
pub const UNDEFINED: u32 = u32::MAX;
const VERSION: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub tag: u16,
    pub id: u32,
    pub perm: u16,
}

impl Entry {
    pub fn new(tag: u16, id: u32, perm: u16) -> Self {
        let id = if matches!(tag, USER | GROUP) { id } else { UNDEFINED };
        Entry { tag, id, perm }
    }
    /// Whether the mask limits this entry: named users, the owning group,
    /// and named groups.
    pub fn masked(&self) -> bool {
        matches!(self.tag, USER | GROUP_OBJ | GROUP)
    }
    fn key(&self) -> (u16, u32) {
        (self.tag, if matches!(self.tag, USER | GROUP) { self.id } else { 0 })
    }
}

/// What makes an ACL invalid, with the index of the entry where the check
/// found it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    Multiple,
    Duplicate,
    Missing,
}

impl Problem {
    pub fn text(self) -> &'static str {
        match self {
            Problem::Multiple => "Multiple entries of same type",
            Problem::Duplicate => "Duplicate entries",
            Problem::Missing => "Missing or wrong entry",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Acl(pub Vec<Entry>);

impl Acl {
    /// The three entries that the permission bits of a mode give.
    pub fn from_mode(mode: u32) -> Acl {
        let bits = |shift: u32| ((mode >> shift) & 7) as u16;
        Acl(vec![
            Entry::new(USER_OBJ, UNDEFINED, bits(6)),
            Entry::new(GROUP_OBJ, UNDEFINED, bits(3)),
            Entry::new(OTHER, UNDEFINED, bits(0)),
        ])
    }

    /// The stored form, or `None` when it is not one.
    pub fn decode(bytes: &[u8]) -> Option<Acl> {
        let (version, records) = bytes.split_first_chunk::<4>()?;
        if u32::from_le_bytes(*version) != VERSION || records.len() % 8 != 0 {
            return None;
        }
        let entries = records
            .chunks_exact(8)
            .map(|r| Entry {
                tag: u16::from_le_bytes([r[0], r[1]]),
                perm: u16::from_le_bytes([r[2], r[3]]),
                id: u32::from_le_bytes([r[4], r[5], r[6], r[7]]),
            })
            .collect();
        let mut acl = Acl(entries);
        acl.sort();
        Some(acl)
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = VERSION.to_le_bytes().to_vec();
        for e in &self.0 {
            bytes.extend_from_slice(&e.tag.to_le_bytes());
            bytes.extend_from_slice(&e.perm.to_le_bytes());
            bytes.extend_from_slice(&e.id.to_le_bytes());
        }
        bytes
    }

    /// The order the text forms and the check use: the owner, named users by
    /// ID, the owning group, named groups by ID, the mask, and others. Equal
    /// entries keep their order.
    pub fn sort(&mut self) {
        self.0.sort_by_key(Entry::key);
    }

    pub fn get(&self, tag: u16, id: u32) -> Option<&Entry> {
        let key = Entry::new(tag, id, 0).key();
        self.0.iter().find(|e| e.key() == key)
    }

    /// Set an entry's permissions, adding it in order when it is missing.
    pub fn put(&mut self, tag: u16, id: u32, perm: u16) {
        let entry = Entry::new(tag, id, perm);
        match self.0.iter_mut().find(|e| e.key() == entry.key()) {
            Some(e) => e.perm = perm,
            None => {
                let at = self.0.partition_point(|e| e.key() < entry.key());
                self.0.insert(at, entry);
            }
        }
    }

    pub fn remove(&mut self, tag: u16, id: u32) {
        let key = Entry::new(tag, id, 0).key();
        self.0.retain(|e| e.key() != key);
    }

    pub fn mask(&self) -> Option<u16> {
        self.get(MASK, UNDEFINED).map(|e| e.perm)
    }

    pub fn has_named(&self) -> bool {
        self.0.iter().any(|e| matches!(e.tag, USER | GROUP))
    }

    /// Whether the permission bits say all the ACL does.
    pub fn is_minimal(&self) -> bool {
        self.0.iter().all(|e| matches!(e.tag, USER_OBJ | GROUP_OBJ | OTHER))
    }

    /// The union of the entries the mask limits.
    pub fn group_class(&self) -> u16 {
        self.0.iter().filter(|e| e.masked()).fold(0, |union, e| union | e.perm)
    }

    /// The permission bits of the mode the ACL gives: the group bits are
    /// the mask's when there is one.
    pub fn mode_bits(&self) -> u32 {
        let perm = |tag| self.get(tag, UNDEFINED).map_or(0, |e| u32::from(e.perm & 7));
        let group = self.mask().map_or_else(|| perm(GROUP_OBJ), |m| u32::from(m & 7));
        perm(USER_OBJ) << 6 | group << 3 | perm(OTHER)
    }

    /// Check a sorted ACL: one owner, one owning group, and one other entry,
    /// unique named entries, and a mask when there are named entries. The
    /// index is that of the entry where the walk found the problem, or the
    /// entry count when the end shows an entry missing.
    pub fn check(&self) -> Result<(), (Problem, usize)> {
        let (mut user, mut group, mut mask, mut other, mut named) = (false, false, false, false, false);
        let mut last: Option<(u16, u32)> = None;
        for (i, e) in self.0.iter().enumerate() {
            let fail = |problem| Err((problem, i));
            match e.tag {
                USER_OBJ if user => return fail(Problem::Multiple),
                USER_OBJ => user = true,
                USER | GROUP_OBJ if !user => return fail(Problem::Missing),
                GROUP_OBJ if group => return fail(Problem::Multiple),
                GROUP_OBJ => group = true,
                GROUP | MASK | OTHER if !user || !group => return fail(Problem::Missing),
                MASK if mask => return fail(Problem::Multiple),
                MASK => mask = true,
                OTHER if other => return fail(Problem::Multiple),
                OTHER if named && !mask => return fail(Problem::Missing),
                OTHER => other = true,
                USER | GROUP => {}
                _ => return fail(Problem::Missing),
            }
            if matches!(e.tag, USER | GROUP) {
                if last == Some((e.tag, e.id)) {
                    return fail(Problem::Duplicate);
                }
                named = true;
            }
            last = Some((e.tag, e.id));
        }
        if user && group && other {
            Ok(())
        } else {
            Err((Problem::Missing, self.0.len()))
        }
    }
}

/// `rwx`, with a dash for each permission absent.
pub fn perm_text(perm: u16) -> String {
    let mut text = String::with_capacity(3);
    for (bit, ch) in [(4, 'r'), (2, 'w'), (1, 'x')] {
        text.push(if perm & bit != 0 { ch } else { '-' });
    }
    text
}

/// A name or path as the text forms show it: a backslash, white space, and
/// control bytes become a backslash and three octal digits.
pub fn escape(bytes: &[u8]) -> String {
    let mut out = Vec::with_capacity(bytes.len());
    for &b in bytes {
        if b == b'\\' || b.is_ascii_whitespace() || b < 0x20 || b == 0x7f {
            out.extend_from_slice(format!("\\{b:03o}").as_bytes());
        } else {
            out.push(b);
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The text of an entry's qualifier: the account or group name, or the ID
/// when there is none or numbers were asked for.
pub fn qualifier(tag: u16, id: u32, numeric: bool) -> String {
    let name = if numeric {
        None
    } else if tag == USER {
        bu_sys::owner_name(id)
    } else {
        bu_sys::group_name(id)
    };
    name.map_or_else(|| id.to_string(), |n: OsString| escape(n.as_bytes()))
}

/// The long text form of an entry: `user:joe:rw-`.
pub fn long_entry(e: &Entry, numeric: bool) -> String {
    let (word, qualified) = tag_word(e.tag, false);
    let name = if qualified { qualifier(e.tag, e.id, numeric) } else { String::new() };
    format!("{word}:{name}:{}", perm_text(e.perm))
}

/// The short text form of an ACL: `u::rw-,u:joe:r--,g::r--,m::r--,o::---`,
/// each entry after the prefix.
pub fn short_text(acl: &Acl, prefix: &str, numeric: bool) -> String {
    let entries: Vec<String> = acl
        .0
        .iter()
        .map(|e| {
            let (word, qualified) = tag_word(e.tag, true);
            let name = if qualified { qualifier(e.tag, e.id, numeric) } else { String::new() };
            format!("{prefix}{word}:{name}:{}", perm_text(e.perm))
        })
        .collect();
    entries.join(",")
}

fn tag_word(tag: u16, short: bool) -> (&'static str, bool) {
    let (long, short_word, qualified) = match tag {
        USER_OBJ => ("user", "u", false),
        USER => ("user", "u", true),
        GROUP_OBJ => ("group", "g", false),
        GROUP => ("group", "g", true),
        MASK => ("mask", "m", false),
        _ => ("other", "o", false),
    };
    (if short { short_word } else { long }, qualified)
}

/// A qualifier's ID: the backslash escapes undone, then an account or group
/// of that name, then a number in C's notation (decimal, 0x hexadecimal, or
/// 0 octal).
pub fn lookup(tag: u16, text: &[u8]) -> Option<u32> {
    let name = unescape(text);
    let found = if tag == USER { bu_sys::acl::user_id(&name) } else { bu_sys::acl::group_id(&name) };
    found.or_else(|| number(&name)).filter(|&id| id != UNDEFINED)
}

fn number(text: &[u8]) -> Option<u32> {
    let text = std::str::from_utf8(text).ok()?;
    let (digits, radix) = if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        (hex, 16)
    } else if text.len() > 1 && text.starts_with('0') {
        (&text[1..], 8)
    } else {
        (text, 10)
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(digits, radix).ok()
}

fn unescape(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let octal = text.get(i + 1..i + 4).filter(|d| d.iter().all(|b| (b'0'..=b'7').contains(b)));
        match (text[i], octal) {
            (b'\\', Some(d)) => {
                out.push(d.iter().fold(0u8, |n, b| n.wrapping_mul(8) + (b - b'0')));
                i += 4;
            }
            (b'\\', None) if text.get(i + 1) == Some(&b'\\') => {
                out.push(b'\\');
                i += 2;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    out
}

/// One entry of setfacl's ACL argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpecEntry {
    pub default: bool,
    pub tag: u16,
    pub id: u32,
    pub perm: Option<Perm>,
}

/// Permissions as setfacl reads them: `X` grants execute only to a
/// directory or a file some entry may already execute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Perm {
    pub bits: u16,
    pub search: bool,
}

impl Perm {
    pub fn resolve(self, executable: bool) -> u16 {
        self.bits | if self.search && executable { 1 } else { 0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpecError {
    /// The 1-based position of the byte where reading stopped.
    Near(usize),
    /// The argument ended before an entry's permissions.
    Incomplete,
}

fn skip_blank(text: &[u8], mut at: usize) -> usize {
    while text.get(at).is_some_and(|b| b.is_ascii_whitespace()) {
        at += 1;
    }
    at
}

fn word_end(text: &[u8], mut at: usize) -> usize {
    while text.get(at).is_some_and(|&b| b != b':' && b != b',' && !b.is_ascii_whitespace()) {
        at += 1;
    }
    at
}

/// setfacl's ACL argument: entries separated by commas, each
/// `[d[efault]:][u[ser]:]uid[:perms]`, `[d[efault]:]g[roup]:gid[:perms]`,
/// `[d[efault]:]m[ask][:][:perms]`, or `[d[efault]:]o[ther][:][:perms]`, with
/// blanks allowed beside the colons. Entries to set need permissions and
/// entries to remove take none. The error names the byte where reading
/// stopped.
pub fn parse_spec(text: &[u8], with_perms: bool, defaults: bool) -> Result<Vec<SpecEntry>, SpecError> {
    let near = |at: usize| SpecError::Near(at + 1);
    let mut entries = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let mut start = at;
        let mut end = word_end(text, at);
        let mut entry = SpecEntry { default: false, tag: 0, id: UNDEFINED, perm: None };
        let word = &text[start..end];
        if matches!(word, b"d" | b"default") && text.get(skip_blank(text, end)) == Some(&b':') {
            if !defaults {
                return Err(near(start));
            }
            entry.default = true;
            at = skip_blank(text, skip_blank(text, end) + 1);
            start = at;
            end = word_end(text, at);
        }
        let word = &text[start..end];
        at = end;
        match word {
            b"u" | b"user" | b"g" | b"group" => {
                let named = if word[0] == b'u' { USER } else { GROUP };
                at = skip_blank(text, at);
                match text.get(at) {
                    Some(b':') => at += 1,
                    None => return Err(SpecError::Incomplete),
                    Some(_) => return Err(near(at)),
                }
                at = skip_blank(text, at);
                let end = word_end(text, at);
                if end == at {
                    entry.tag = if named == USER { USER_OBJ } else { GROUP_OBJ };
                } else {
                    entry.tag = named;
                    entry.id = lookup(named, &text[at..end]).ok_or(near(at))?;
                }
                at = qualified_perms_start(text, end).map_err(|()| near(skip_blank(text, end)))?;
            }
            b"m" | b"mask" | b"o" | b"other" => {
                entry.tag = if word[0] == b'm' { MASK } else { OTHER };
                at = skip_blank(text, at);
                if text.get(at) == Some(&b':') {
                    at = skip_blank(text, at + 1);
                    if text.get(at) == Some(&b':') {
                        at += 1;
                    }
                }
            }
            _ => {
                entry.tag = USER;
                entry.id = if word.is_empty() { None } else { lookup(USER, word) }.ok_or(near(start))?;
                at = qualified_perms_start(text, end).map_err(|()| near(skip_blank(text, end)))?;
            }
        }
        at = skip_blank(text, at);
        let perm_start = at;
        entry.perm = parse_perm(text, &mut at)?;
        at = skip_blank(text, at);
        match (with_perms, entry.perm) {
            (true, None) if at == text.len() => return Err(SpecError::Incomplete),
            (true, None) => return Err(near(at)),
            (false, Some(_)) => return Err(near(perm_start)),
            _ => {}
        }
        match text.get(at) {
            None => {}
            Some(b',') => at += 1,
            Some(_) => return Err(near(at)),
        }
        entries.push(entry);
    }
    Ok(entries)
}

/// After a qualifier: the start of the permissions after a colon, or the
/// end of the entry; anything else is an error.
fn qualified_perms_start(text: &[u8], end: usize) -> Result<usize, ()> {
    let at = skip_blank(text, end);
    match text.get(at) {
        Some(b':') => Ok(at + 1),
        None | Some(b',') => Ok(at),
        Some(_) => Err(()),
    }
}

fn parse_perm(text: &[u8], at: &mut usize) -> Result<Option<Perm>, SpecError> {
    if let Some(&digit @ b'0'..=b'7') = text.get(*at) {
        *at += 1;
        return Ok(Some(Perm { bits: u16::from(digit - b'0'), search: false }));
    }
    let mut perm: Option<Perm> = None;
    while let Some(&b) = text.get(*at) {
        let bit = match b {
            b'r' => 4,
            b'w' => 2,
            b'x' => 1,
            b'X' => 8,
            b'-' => 0,
            _ => break,
        };
        let p = perm.get_or_insert(Perm { bits: 0, search: false });
        let repeated = if bit == 8 { std::mem::replace(&mut p.search, true) } else { p.bits & bit != 0 };
        if repeated {
            return Err(SpecError::Near(*at + 1));
        }
        if bit != 8 {
            p.bits |= bit;
        }
        *at += 1;
    }
    Ok(perm)
}

/// The short or long text form as acl_from_text(3) reads it, for chacl:
/// comma-separated `tag:qualifier:perms` entries with blanks beside the
/// separators. The entries keep their order; `None` when the text is not an
/// ACL.
pub fn from_text(text: &[u8]) -> Option<Acl> {
    let mut acl = Acl::default();
    for entry in text.split(|&b| b == b',') {
        let mut fields = entry.split(|&b| b == b':').map(|f| f.trim_ascii());
        let (tag, name, perms) = (fields.next()?, fields.next()?, fields.next()?);
        if fields.next().is_some() {
            return None;
        }
        let tag = match (tag, name.is_empty()) {
            (b"u" | b"user", true) => USER_OBJ,
            (b"u" | b"user", false) => USER,
            (b"g" | b"group", true) => GROUP_OBJ,
            (b"g" | b"group", false) => GROUP,
            (b"m" | b"mask", true) => MASK,
            (b"o" | b"other", true) => OTHER,
            _ => return None,
        };
        let id = if name.is_empty() { UNDEFINED } else { lookup(tag, name)? };
        let mut perm = 0;
        for &b in perms {
            let bit = match b {
                b'r' => 4,
                b'w' => 2,
                b'x' => 1,
                b'-' => 0,
                _ => return None,
            };
            if perm & bit != 0 {
                return None;
            }
            perm |= bit;
        }
        acl.0.push(Entry::new(tag, id, perm));
    }
    Some(acl)
}

#[cfg(test)]
mod tests;
