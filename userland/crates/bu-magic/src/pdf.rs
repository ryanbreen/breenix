//! ISO 32000-1 documents.
use crate::Match;

/// Section 7.5.2: the first line is `%PDF-` and a version such as 1.7.
pub fn identify(head: &[u8]) -> Option<Match> {
    let after = head.strip_prefix(b"%PDF-")?;
    let mut text = String::from("PDF document");
    if let [major @ b'0'..=b'9', b'.', minor @ b'0'..=b'9', ..] = after {
        text.push_str(&format!(
            ", version {}.{}",
            char::from(*major),
            char::from(*minor)
        ));
    }
    if let Some(count) = pages(after) {
        text.push_str(&format!(", {count} page(s)"));
    }
    Some(Match::new(text, "application/pdf").extensions("pdf"))
}

/// Section 7.7.3.2: a page tree node has the type Pages and counts the pages
/// below it. The root is the node with no Parent. A tree inside an object
/// stream (7.5.7) is compressed and stays unseen.
fn pages(bytes: &[u8]) -> Option<u32> {
    let mut best = None;
    for object in split(bytes, b"endobj") {
        if name_after(object, b"/Type") != Some(b"/Pages") {
            continue;
        }
        let Some(count) = value(object, b"/Count") else {
            continue;
        };
        let digits = count.iter().take_while(|b| b.is_ascii_digit()).count();
        let Some(count) = std::str::from_utf8(&count[..digits])
            .ok()
            .and_then(|s| s.parse().ok())
        else {
            continue;
        };
        if value(object, b"/Parent").is_none() {
            return Some(count);
        }
        best = best.or(Some(count));
    }
    best
}

fn find(bytes: &[u8], key: &[u8]) -> Option<usize> {
    bytes.windows(key.len()).position(|window| window == key)
}
fn split<'a>(mut rest: &'a [u8], key: &'a [u8]) -> impl Iterator<Item = &'a [u8]> {
    std::iter::from_fn(move || {
        let end = find(rest, key)?;
        let part = &rest[..end];
        rest = &rest[end + key.len()..];
        Some(part)
    })
}
/// The bytes after a name (7.3.5), past any white space.
fn value<'a>(bytes: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    let mut rest = bytes;
    loop {
        rest = &rest[find(rest, key)? + key.len()..];
        // A regular character would make this a longer name, as in /Type1.
        if !rest.first().is_some_and(u8::is_ascii_alphanumeric) {
            return Some(rest.trim_ascii_start());
        }
    }
}
fn name_after<'a>(bytes: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    let name = value(bytes, key)?;
    let end = name
        .iter()
        .skip(1)
        .take_while(|b| b.is_ascii_alphanumeric());
    Some(&name[..name.len().min(1 + end.count())])
}
