//! Find the references in a document as it arrives. Common HTML links and
//! embedded CSS url(...) values are matched as octets. Only an unfinished
//! token is held back, so the size of a page does not limit the scan.
use std::io::{self, Write};

// Longer than any reference the URL parser accepts, with room for the
// white space around it.
const HELD: usize = 16 * 1024;
const REFERENCE: usize = 8192;

/// The elements whose content is text, where `<!--` starts no comment.
const RAW: [&[u8]; 4] = [b"script", b"style", b"textarea", b"title"];

/// Where in an HTML document the scan is.
#[derive(Clone, Copy, Default, PartialEq)]
enum Place {
    #[default]
    Text,
    /// Inside a tag, with the raw element that it starts.
    Tag(Option<&'static [u8]>),
    /// Up to the end tag of this element.
    Raw(&'static [u8]),
    Comment,
}

#[derive(Default)]
pub(super) struct Links {
    tail: Vec<u8>,
    place: Place,
    in_base: bool,
    /// The first base href in the document.
    pub base: Option<Vec<u8>>,
    pub found: Vec<Box<[u8]>>,
}

impl Links {
    /// Scan a style sheet. It has no HTML comments, so treat it like the
    /// content of an element that does not end.
    pub fn css() -> Self {
        Self {
            place: Place::Raw(b"style sheet"),
            ..Self::default()
        }
    }

    /// Match what a document that ends here leaves undecided.
    pub fn finish(&mut self) {
        self.scan(true);
    }

    fn scan(&mut self, last: bool) {
        let page = std::mem::take(&mut self.tail);
        let mut at = 0;
        while at < page.len() {
            match self.token(&page[at..], last) {
                Some(used) => at += used,
                None => break,
            }
        }
        self.tail = page[at..].to_vec();
    }

    /// Consume one token, or wait when later bytes could change it.
    fn token(&mut self, page: &[u8], last: bool) -> Option<usize> {
        let last = last || page.len() >= HELD;
        if self.place == Place::Comment {
            if page[0] != b'-' {
                return Some(page.iter().position(|b| *b == b'-').unwrap_or(page.len()));
            }
            if page.len() < 4 && !last {
                return None;
            }
            let mut ends = [b"-->".as_slice(), b"--!>"].into_iter();
            let end = ends.find(|end| page.starts_with(end));
            if end.is_some() {
                self.place = Place::Text;
            }
            return Some(end.map_or(1, |end| end.len()));
        }
        if page[0] == b'<' {
            // Enough for the longest end tag in RAW and the byte after it.
            if page.len() < 11 && !last {
                return None;
            }
            return Some(self.markup(page));
        }
        if page[0] == b'>' {
            self.in_base = false;
            if let Place::Tag(raw) = self.place {
                self.place = raw.map_or(Place::Text, Place::Raw);
            }
            return Some(1);
        }
        let n = page
            .iter()
            .take_while(|b| b.is_ascii_alphanumeric() || **b == b'-')
            .count();
        if n == 0 {
            return Some(1);
        }
        if n == page.len() && !last {
            return None;
        }
        let key = &page[..n];
        let css = key.eq_ignore_ascii_case(b"url");
        let href = key.eq_ignore_ascii_case(b"href");
        if !css && !href && !key.eq_ignore_ascii_case(b"src") {
            return Some(n);
        }
        let rest = page[n..].trim_ascii_start();
        if rest.is_empty() && !last {
            return None;
        }
        let Some(rest) = rest.strip_prefix(if css { b"(" } else { b"=" }) else {
            return Some(n);
        };
        let mut rest = rest.trim_ascii_start();
        let quote = rest.first().copied().filter(|b| matches!(b, b'\'' | b'"'));
        if quote.is_some() {
            rest = &rest[1..];
        }
        let end = rest.iter().position(|b| match quote {
            Some(q) => *b == q,
            None => b.is_ascii_whitespace() || *b == b'>' || css && *b == b')',
        });
        if end.is_none() && !last {
            return None;
        }
        let end = end.unwrap_or(rest.len());
        self.reference(rest[..end].trim_ascii(), href);
        Some(page.len() - rest.len() + end)
    }

    /// Note what a `<` starts, and return the bytes it takes.
    fn markup(&mut self, page: &[u8]) -> usize {
        let name = page[1..].strip_prefix(b"/").unwrap_or(&page[1..]);
        let end = name.len() + 1 < page.len();
        let n = name
            .iter()
            .take_while(|b| b.is_ascii_alphanumeric())
            .count();
        let (name, rest) = name.split_at(n);
        let whole = rest
            .first()
            .is_some_and(|b| b.is_ascii_whitespace() || matches!(b, b'/' | b'>'));
        if let Place::Raw(element) = self.place {
            if end && whole && name.eq_ignore_ascii_case(element) {
                self.place = Place::Tag(None);
            }
            return 1;
        }
        self.in_base = !end && whole && name.eq_ignore_ascii_case(b"base");
        if self.place == Place::Text && page.starts_with(b"<!--") {
            // `<!-->` and `<!--->` are whole comments.
            for empty in [b"<!-->".as_slice(), b"<!--->"] {
                if page.starts_with(empty) {
                    return empty.len();
                }
            }
            self.place = Place::Comment;
            return 4;
        }
        if name.first().is_some_and(u8::is_ascii_alphabetic) {
            let mut raw = RAW.into_iter().filter(|_| !end && whole);
            self.place = Place::Tag(raw.find(|raw| name.eq_ignore_ascii_case(raw)));
        }
        1
    }

    fn reference(&mut self, value: &[u8], href: bool) {
        if value.len() > REFERENCE {
            return;
        }
        let mut raw = Vec::with_capacity(value.len());
        let mut rest = value;
        while let Some((&byte, tail)) = rest.split_first() {
            if let Some((char, tail)) = numeric(rest) {
                raw.extend(char.encode_utf8(&mut [0; 4]).as_bytes());
                rest = tail;
                continue;
            }
            raw.push(byte);
            rest = if byte == b'&' {
                tail.strip_prefix(b"amp;").unwrap_or(tail)
            } else {
                tail
            };
        }
        if raw.is_empty() || raw.starts_with(b"#") {
            return;
        }
        if !(self.in_base && href) {
            self.found.push(raw.into());
        } else if self.base.is_none() {
            self.base = Some(raw);
        }
    }
}

/// Take an HTML numeric character reference such as `&#38;` or `&#x26;` from
/// the front. The semicolon is optional, and a number that is not a character
/// gives U+FFFD.
fn numeric(text: &[u8]) -> Option<(char, &[u8])> {
    let digits = text.strip_prefix(b"&#")?;
    let (base, digits) = match digits {
        [b'x' | b'X', digits @ ..] => (16, digits),
        _ => (10, digits),
    };
    let digit = |b: &u8| char::from(*b).to_digit(base);
    let n = digits.iter().take_while(|b| digit(b).is_some()).count();
    if n == 0 {
        return None;
    }
    let (digits, rest) = digits.split_at(n);
    let code = digits
        .iter()
        .filter_map(digit)
        .fold(0u32, |n, d| n.saturating_mul(base).saturating_add(d));
    let char = char::from_u32(code)
        .filter(|c| *c != '\0')
        .unwrap_or(char::REPLACEMENT_CHARACTER);
    Some((char, rest.strip_prefix(b";").unwrap_or(rest)))
}

impl Write for Links {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.tail.extend_from_slice(data);
        self.scan(false);
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn splits_do_not_change_links() {
    let page = b"<base target=x href='/d/'><a href = \"a&amp;b\">x</a><img data-src=no src=c>\
        <style>i{background:url( 'e f' ) url(g)}</style><a href=#top><a href=last";
    let mut whole = Links::default();
    whole.write_all(page).unwrap();
    whole.finish();
    let found: Vec<&[u8]> = whole.found.iter().map(|v| &v[..]).collect();
    assert_eq!(found, [b"a&b".as_slice(), b"c", b"e f", b"g", b"last"]);
    assert_eq!(whole.base.as_deref(), Some(b"/d/".as_slice()));
    let mut bytes = Links::default();
    for byte in page {
        bytes.write_all(&[*byte]).unwrap();
    }
    bytes.finish();
    assert_eq!(bytes.found, whole.found);
    assert_eq!(bytes.base, whole.base);
}

#[test]
fn links_beyond_four_mebibytes() {
    let mut links = Links::default();
    for _ in 0..5 * 256 {
        links.write_all(&[b' '; 4096]).unwrap();
        assert!(links.tail.len() <= HELD);
    }
    links.write_all(b"<a href='late'>").unwrap();
    links.finish();
    assert_eq!(links.found, [Box::from(b"late".as_slice())]);
}

#[test]
fn numeric_references() {
    for (value, url) in [
        ("/p?x=1&#38;y=2", "/p?x=1&y=2"),
        ("/p?x=1&#x26;y&#X3D;2", "/p?x=1&y=2"),
        ("/p?a&#38b", "/p?a&b"),
        // One pass only, and no digits means no reference.
        ("/p?a&amp;#38;b", "/p?a&#38;b"),
        ("/p?a&#;b&#x;&", "/p?a&#;b&#x;&"),
        (
            "/&#233;&#0;&#xD800;&#99999999999;",
            "/\u{e9}\u{fffd}\u{fffd}\u{fffd}",
        ),
    ] {
        let mut links = Links::default();
        write!(links, "<a href=\"{value}\"><a href='&#35;top'>").unwrap();
        links.finish();
        assert_eq!(links.found, [Box::from(url.as_bytes())], "{value}");
    }
}

#[test]
fn comments_hide_links() {
    let mut sheet = Links::css();
    sheet.write_all(b"<!-- i{background:url(1)} -->").unwrap();
    sheet.finish();
    assert_eq!(sheet.found, [Box::from(b"1".as_slice())]);
    for (page, expected) in [
        (
            "<!-- <a href=/old>old</a> --><a href=/ok>",
            &["/ok"] as &[&str],
        ),
        (
            "<!--><a href=1><!---><a href=2><!----><a href=3>",
            &["1", "2", "3"],
        ),
        (
            "<!-- > -- -> <a href=no> --!><a href=1><!-- <a href=no>",
            &["1"],
        ),
        // Elsewhere the same characters do not start a comment.
        (
            "<style><!-- i{background:url(1)} --></style><a href=2>",
            &["1", "2"],
        ),
        (
            "<script src=1>s='<!--</scripts>'</script ><a title='<!--' href=2>",
            &["1", "2"],
        ),
        (
            "<title><!--</title><style><!--</STYLE><!--<a href=no>--><a href=1>",
            &["1"],
        ),
    ] {
        for size in [1, page.len()] {
            let mut links = Links::default();
            for part in page.as_bytes().chunks(size) {
                links.write_all(part).unwrap();
            }
            links.finish();
            let found: Vec<_> = links
                .found
                .iter()
                .map(|v| std::str::from_utf8(v).unwrap())
                .collect();
            assert_eq!(found, expected, "{page}");
        }
    }
}
