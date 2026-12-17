//! Strict, borrowed records: a bad line is unusable, its neighbours still parse.

pub fn valid_name(name: &[u8]) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && (name[0].is_ascii_lowercase() || name[0] == b'_')
        && name
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(b))
}

pub fn id(text: &[u8]) -> Option<u32> {
    if text.is_empty() || !text.iter().all(u8::is_ascii_digit) {
        return None;
    }
    text.iter()
        .try_fold(0u32, |n, b| {
            n.checked_mul(10)?.checked_add((b - b'0') as u32)
        })
        .filter(|n| *n != u32::MAX)
}

pub fn fields<const N: usize>(line: &[u8]) -> Option<[&[u8]; N]> {
    if line.iter().any(|b| b.is_ascii_control()) {
        return None;
    }
    core::str::from_utf8(line).ok()?;
    let mut out = [&[][..]; N];
    let mut parts = line.split(|b| *b == b':');
    for slot in &mut out {
        *slot = parts.next()?;
    }
    if parts.next().is_some() {
        None
    } else {
        Some(out)
    }
}

pub fn absolute(path: &[u8]) -> bool {
    path.starts_with(b"/")
        && !path.is_empty()
        && (path == b"/"
            || path
                .split(|b| *b == b'/')
                .skip(1)
                .all(|p| !p.is_empty() && p != b"." && p != b".."))
}

#[derive(Debug)]
pub struct Passwd<'a> {
    pub fields: [&'a [u8]; 7],
    pub uid: u32,
    pub gid: u32,
}
impl<'a> Passwd<'a> {
    pub fn parse(line: &'a [u8]) -> Option<Self> {
        let f = fields::<7>(line)?;
        if !valid_name(f[0]) || f[1] != b"x" || !absolute(f[5]) || !absolute(f[6]) {
            return None;
        }
        Some(Self {
            uid: id(f[2])?,
            gid: id(f[3])?,
            fields: f,
        })
    }
}

#[derive(Debug)]
pub struct Group<'a> {
    pub fields: [&'a [u8]; 4],
    pub gid: u32,
}
impl<'a> Group<'a> {
    pub fn parse(line: &'a [u8]) -> Option<Self> {
        let f = fields::<4>(line)?;
        if !valid_name(f[0])
            || f[1] != b"x"
            || (!f[3].is_empty() && !f[3].split(|b| *b == b',').all(valid_name))
        {
            return None;
        }
        Some(Self {
            gid: id(f[2])?,
            fields: f,
        })
    }
}
