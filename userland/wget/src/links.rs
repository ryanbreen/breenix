//! Find the references in a document as it arrives. Common HTML links and
//! embedded CSS url(...) values are matched as octets. Only an unfinished
//! token is held back, so the size of a page does not limit the scan.
use std::io::{self, Write};

// Longer than any reference the URL parser accepts, with room for the
// white space around it.
const HELD: usize = 16 * 1024;
const REFERENCE: usize = 8192;

#[derive(Default)]
pub(super) struct Links {
    tail: Vec<u8>,
    in_base: bool,
    /// The first base href in the document.
    pub base: Option<Vec<u8>>,
    pub found: Vec<Box<[u8]>>,
}

impl Links {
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
        if page[0] == b'<' {
            if page.len() < 6 && !last {
                return None;
            }
            self.in_base = page
                .get(1..5)
                .is_some_and(|tag| tag.eq_ignore_ascii_case(b"base"))
                && page.get(5).is_some_and(u8::is_ascii_whitespace);
            return Some(1);
        }
        if page[0] == b'>' {
            self.in_base = false;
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
