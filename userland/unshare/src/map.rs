//! The user and group ID maps of a new user namespace: user_namespaces(7).
use bu_intarg::decimal;
use bu_privilege::User;
use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

/// `count` IDs from `outer` on, seen as `inner` and up in the namespace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub inner: u32,
    pub outer: u32,
    pub count: u32,
}

/// What a --map-users or --map-groups option asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// The caller's first range of subordinate IDs, from 0 on.
    Auto,
    /// The same range, under the numbers it has.
    Subordinate,
    /// Every ID there is.
    All,
    Range(Range),
}

impl Request {
    /// `auto`, `subids`, `all`, INNER:OUTER:COUNT, or the older
    /// OUTER,INNER,COUNT.
    pub fn parse(text: &OsStr) -> Option<Self> {
        match text.as_bytes() {
            b"auto" => return Some(Self::Auto),
            b"subids" => return Some(Self::Subordinate),
            b"all" => return Some(Self::All),
            _ => {}
        }
        let numbers = |separator: u8| {
            let number = |part: &[u8]| decimal(OsStr::from_bytes(part), 0, u32::MAX.into()).ok().map(|n| n as u32);
            let numbers: Option<Vec<u32>> = text.as_bytes().split(|&b| b == separator).map(number).collect();
            <[u32; 3]>::try_from(numbers?).ok()
        };
        let new = numbers(b':').map(|[inner, outer, count]| Range { inner, outer, count });
        let range = new.or_else(|| numbers(b',').map(|[outer, inner, count]| Range { inner, outer, count }))?;
        // The last ID of each side is a 32-bit number too.
        let fits = |first: u32| first.checked_add(range.count.saturating_sub(1)).is_some();
        (fits(range.inner) && fits(range.outer)).then_some(Self::Range(range))
    }
}

/// The first range that a subuid(5) or subgid(5) file gives a user, by name or
/// by number.
pub fn subordinate(text: &[u8], user: &User) -> Option<Range> {
    text.split(|&b| b == b'\n').find_map(|line| {
        let mut fields = line.split(|&b| b == b':');
        let owner = OsStr::from_bytes(fields.next()?);
        let mut number = || decimal(OsStr::from_bytes(fields.next()?), 0, u32::MAX.into()).ok().map(|n| n as u32);
        let (first, count) = (number()?, number()?);
        let owned = owner == user.name || decimal(owner, 0, u32::MAX.into()) == Ok(user.uid.into());
        owned.then_some(Range { inner: 0, outer: first, count })
    })
}

/// The IDs that this process's own namespace has, each as itself:
/// /proc/self/uid_map lists them in lines of INNER OUTER COUNT.
pub fn all(text: &str) -> Vec<Range> {
    let line = |line: &str| {
        let mut words = line.split_ascii_whitespace();
        let inner = words.next()?.parse().ok()?;
        let count = words.nth(1)?.parse().ok()?;
        Some(Range { inner, outer: inner, count })
    };
    text.lines().filter_map(line).collect()
}

/// The parts of `count` IDs from `first` on that remain without the one ID
/// `taken`.
fn without(first: u32, count: u32, taken: u32) -> [(u32, u32); 2] {
    match taken.checked_sub(first).filter(|&offset| offset < count) {
        // The part after the ID may be empty, at an ID past the last one.
        Some(offset) => [(first, offset), (taken.wrapping_add(1), count - offset - 1)],
        None => [(first, count), (first, 0)],
    }
}

/// The ranges, with one more ID mapped by itself. No ID may be mapped twice,
/// so that one is left out of the ranges on both sides. What remains of each
/// range is matched in order, and an ID without a partner stays unmapped.
pub fn combine(single: Option<(u32, u32)>, ranges: &[Range]) -> Vec<Range> {
    let Some((inner, outer)) = single else {
        return ranges.iter().copied().filter(|range| range.count > 0).collect();
    };
    let mut lines = vec![Range { inner, outer, count: 1 }];
    for range in ranges {
        let mut inners = without(range.inner, range.count, inner).into_iter().filter(|part| part.1 > 0);
        let mut outers = without(range.outer, range.count, outer).into_iter().filter(|part| part.1 > 0);
        let (mut left, mut right) = (inners.next(), outers.next());
        while let (Some((a, some)), Some((b, others))) = (left, right) {
            let count = some.min(others);
            lines.push(Range { inner: a, outer: b, count });
            left = if some > count { Some((a + count, some - count)) } else { inners.next() };
            right = if others > count { Some((b + count, others - count)) } else { outers.next() };
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(single: (u32, u32), ranges: &[(u32, u32, u32)]) -> Vec<(u32, u32, u32)> {
        let ranges: Vec<_> = ranges.iter().map(|&(inner, outer, count)| Range { inner, outer, count }).collect();
        combine(Some(single), &ranges).iter().map(|range| (range.inner, range.outer, range.count)).collect()
    }

    /// The maps that util-linux 2.41.5's unshare wrote for these options,
    /// observed as a black box in the pinned image.
    #[test]
    fn one_id_is_cut_out_of_the_ranges() {
        assert_eq!(lines((3, 0), &[(0, 0, 10)]), [(3, 0, 1), (0, 1, 3), (4, 4, 6)]);
        assert_eq!(lines((20, 0), &[(0, 0, 10)]), [(20, 0, 1), (0, 1, 9)]);
        assert_eq!(lines((0, 0), &[(0, 0, 10)]), [(0, 0, 1), (1, 1, 9)]);
        assert_eq!(lines((9, 0), &[(0, 0, 10)]), [(9, 0, 1), (0, 1, 9)]);
        assert_eq!(lines((2, 0), &[(0, 5, 10)]), [(2, 0, 1), (0, 5, 2), (3, 7, 7)]);
        assert_eq!(lines((2, 0), &[(5, 0, 10)]), [(2, 0, 1), (5, 1, 9)]);
        assert_eq!(lines((0, 0), &[(0, 0, 1)]), [(0, 0, 1)]);
        assert_eq!(lines((2, 0), &[(0, 10, 5), (10, 0, 5)]), [(2, 0, 1), (0, 10, 2), (3, 12, 2), (10, 1, 4)]);
        assert_eq!(lines((5, 0), &[(0, 0, u32::MAX)]), [(5, 0, 1), (0, 1, 5), (6, 6, u32::MAX - 6)]);
        assert_eq!(lines((0, 65534), &[(0, 200000, 65536)]), [(0, 65534, 1), (1, 200000, 65535)]);
        assert_eq!(lines((u32::MAX, 1), &[(u32::MAX - 1, 1, 2)]), [(u32::MAX, 1, 1), (u32::MAX - 1, 2, 1)]);
    }

    #[test]
    fn a_request_is_a_word_or_three_numbers() {
        let parse = |text: &str| Request::parse(OsStr::new(text));
        let range = |inner, outer, count| Some(Request::Range(Range { inner, outer, count }));
        assert_eq!(parse("1:2:3"), range(1, 2, 3));
        assert_eq!(parse("1,2,3"), range(2, 1, 3));
        assert_eq!(parse("4294967295:0:1"), range(u32::MAX, 0, 1));
        assert_eq!(parse("auto"), Some(Request::Auto));
        // The reference cuts a number that is too large to 32 bits.
        for text in ["", "1:2", "1:2:3:4", "1:2:x", "1,2:3", "-1:0:1", "4294967296:0:1", "4294967295:0:2", "all:x"] {
            assert_eq!(parse(text), None, "{text}");
        }
    }

    #[test]
    fn subordinate_ids_go_by_name_or_number() {
        let text = b"other:1:2\nbad line\nme:300:40\nme:500:60\n7:900:10\n";
        let user = |name: &str, uid| User { name: name.into(), uid, ..User::default() };
        assert_eq!(subordinate(text, &user("me", 7)), Some(Range { inner: 0, outer: 300, count: 40 }));
        assert_eq!(subordinate(text, &user("x", 7)), Some(Range { inner: 0, outer: 900, count: 10 }));
        assert_eq!(subordinate(text, &user("x", 8)), None);
    }
}
