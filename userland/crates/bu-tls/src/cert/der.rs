//! Borrowed DER reader for certificates and signatures. Reject indefinite,
//! non-minimal, overflowing, and truncated lengths before taking a slice.
#[derive(Clone, Copy)]
pub(super) struct Der<'a>(pub(super) &'a [u8]);

impl<'a> Der<'a> {
    pub(super) fn end(self) -> Option<()> {
        self.0.is_empty().then_some(())
    }
    pub(super) fn peek(self) -> Option<u8> {
        self.0.first().copied()
    }
    pub(super) fn read(&mut self, tag: u8) -> Option<&'a [u8]> {
        let (&actual, rest) = self.0.split_first()?;
        let (&len, mut body) = rest.split_first()?;
        if actual != tag || actual & 31 == 31 {
            return None;
        }
        let size = if len < 128 {
            len as usize
        } else {
            if !(129..=132).contains(&len) || body.first() == Some(&0) {
                return None;
            }
            let count = (len - 128) as usize;
            let value = body
                .get(..count)?
                .iter()
                .fold(0usize, |n, &b| (n << 8) | usize::from(b));
            if value < 128 {
                return None;
            }
            body = &body[count..];
            value
        };
        let contents = body.get(..size)?;
        self.0 = &body[size..];
        Some(contents)
    }
    pub(super) fn seq(&mut self) -> Option<Self> {
        self.read(48).map(Self)
    }
    pub(super) fn sequence(raw: &'a [u8]) -> Option<Self> {
        let mut d = Self(raw);
        let seq = d.seq()?;
        d.end()?;
        Some(seq)
    }
    pub(super) fn integer(&mut self) -> Option<&'a [u8]> {
        match self.read(2)? {
            [] => None,
            [0, b, ..] if *b < 128 => None,
            [0, rest @ ..] if !rest.is_empty() => Some(rest),
            n if n[0] < 128 => Some(n),
            _ => None,
        }
    }
    pub(super) fn number(&mut self) -> Option<u32> {
        let bytes = self.integer()?;
        (bytes.len() <= 4).then(|| bytes.iter().fold(0u32, |n, &b| (n << 8) | u32::from(b)))
    }
    pub(super) fn oid(&mut self) -> Option<&'a [u8]> {
        self.read(6)
    }
    pub(super) fn aligned_bits(&mut self) -> Option<&'a [u8]> {
        self.read(3)?.strip_prefix(&[0])
    }
    pub(super) fn flag(&mut self) -> Option<bool> {
        if self.peek() != Some(1) {
            return Some(false);
        }
        (self.read(1)? == [255]).then_some(true)
    }
    pub(super) fn time(&mut self) -> Option<i64> {
        fn digits(raw: &[u8]) -> Option<i64> {
            raw.iter()
                .all(u8::is_ascii_digit)
                .then(|| raw.iter().fold(0, |n, &b| n * 10 + i64::from(b - b'0')))
        }
        let tag = self.peek()?;
        let raw = self.read(tag)?.strip_suffix(b"Z")?;
        let year = match (tag, raw.len()) {
            (23, 12) => {
                let n = digits(&raw[..2])?;
                if n < 50 {
                    2000 + n
                } else {
                    1900 + n
                }
            }
            (24, 14) => digits(&raw[..4])?,
            _ => return None,
        };
        let t = &raw[raw.len() - 10..];
        let month = digits(&t[..2])? as usize;
        let day = digits(&t[2..4])?;
        let h = digits(&t[4..6])?;
        let m = digits(&t[6..8])?;
        let s = digits(&t[8..])?;
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let lengths = [
            31,
            28 + i64::from(leap),
            31,
            30,
            31,
            30,
            31,
            31,
            30,
            31,
            30,
            31,
        ];
        if year < 1
            || !(1..=12).contains(&month)
            || !(1..=lengths[month - 1]).contains(&day)
            || h > 23
            || m > 59
            || s > 59
        {
            return None;
        }
        let before = |y: i64| 365 * y + y / 4 - y / 100 + y / 400;
        let days =
            before(year - 1) - before(1969) + lengths[..month - 1].iter().sum::<i64>() + day - 1;
        Some(days * 86400 + h * 3600 + m * 60 + s)
    }
}
