//! The Info format, from "Info Format Specification" in the Texinfo manual:
//! nodes, their pointers, menus, cross references, indices, and anchors.
use std::{ops::Range, path::PathBuf};

pub struct Node {
    pub name: String,
    pub next: Option<String>,
    pub prev: Option<String>,
    pub up: Option<String>,
    /// From the separator to the start of the header line.
    lead: usize,
    /// The header line and the text.
    text: Range<usize>,
}

/// A name that stands for a place in a node.
struct Anchor {
    name: String,
    node: String,
    /// Bytes from the node's separator.
    offset: usize,
}

pub struct Manual {
    pub path: PathBuf,
    /// The file's name without its directories or a compressor's suffix.
    pub file: String,
    pub nodes: Vec<Node>,
    anchors: Vec<Anchor>,
    text: Vec<u8>,
}

/// A menu entry or a cross reference.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Reference {
    pub menu: bool,
    pub label: String,
    /// A node's name, with "(file)" before it for another manual.
    pub target: String,
    /// An index entry gives a line of the node, from 1 for its header.
    pub line: Option<usize>,
    /// Where it starts in the text.
    pub start: usize,
}

/// What a reader sees of a node.
#[derive(Default)]
pub struct Page {
    /// The header, with only its pointers, and the text.
    pub text: Vec<u8>,
    /// Where the text begins after the header line.
    pub body: usize,
    /// How much of the header is hidden.
    hidden: usize,
    pub references: Vec<Reference>,
    pub index: bool,
}

fn string(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn find(text: &[u8], word: &[u8]) -> Option<usize> {
    text.windows(word.len()).position(|w| w == word)
}

fn line_end(text: &[u8], from: usize) -> usize {
    let end = text[from..].iter().position(|&b| b == b'\n');
    end.map_or(text.len(), |n| from + n + 1)
}

const QUOTE: u8 = 0x7f;

/// A pointer in a header line, and where it starts.
fn pointer(header: &[u8], key: &[u8]) -> Option<(String, usize)> {
    let at = header.windows(key.len()).enumerate().position(|(i, w)| {
        w.eq_ignore_ascii_case(key) && (i == 0 || matches!(header[i - 1], b' ' | b'\t' | b','))
    })?;
    let value = header[at + key.len()..].trim_ascii_start();
    let value = if let Some(quoted) = value.strip_prefix(&[QUOTE]) {
        quoted.split(|&b| b == QUOTE).next()
    } else {
        value.split(|b| matches!(b, b',' | b'\t' | b'\n')).next()
    };
    Some((string(value?.trim_ascii()), at))
}

/// The sections of a file, each after a separator line: where the separator is
/// and where the section starts and ends.
fn sections(text: &[u8]) -> Vec<(usize, Range<usize>)> {
    let mut starts = Vec::new();
    for (at, _) in text.iter().enumerate().filter(|(_, &b)| b == 0x1f) {
        if at > 0 && !matches!(text[at - 1], b'\n' | b'\x0c') {
            continue;
        }
        let mut from = at + 1;
        if text.get(from) == Some(&b'\x0c') {
            from += 1;
        }
        if text.get(from) == Some(&b'\n') {
            starts.push((at, from + 1));
        }
    }
    let ends = starts.iter().skip(1).map(|&(at, _)| at).chain([text.len()]);
    let ends: Vec<usize> = ends.collect();
    starts
        .iter()
        .zip(ends)
        .map(|(&(at, from), end)| {
            let feed = end > from && text[end - 1] == b'\x0c';
            (at, from..end.max(from) - usize::from(feed))
        })
        .collect()
}

/// The files that hold the parts of a split manual.
pub fn parts(text: &[u8]) -> Vec<String> {
    for (_, range) in sections(text) {
        if let Some(list) = text[range].strip_prefix(b"Indirect:\n") {
            return list
                .split(|&b| b == b'\n')
                .filter_map(|line| {
                    let colon = line.iter().rposition(|&b| b == b':')?;
                    Some(string(&line[..colon]))
                })
                .collect();
        }
    }
    Vec::new()
}

impl Manual {
    pub fn new(path: PathBuf, file: String, text: Vec<u8>) -> Self {
        let mut manual = Self {
            path,
            file,
            nodes: Vec::new(),
            anchors: Vec::new(),
            text: Vec::new(),
        };
        manual.append(&text);
        manual
    }

    /// Add the nodes of a file: the manual's own, or a part of it.
    pub fn append(&mut self, text: &[u8]) {
        let base = self.text.len();
        self.text.extend_from_slice(text);
        for (at, range) in sections(text) {
            let section = &text[range.clone()];
            let header = &section[..line_end(section, 0)];
            if section.starts_with(b"Tag Table:\n") {
                self.tags(section);
            } else if let Some((name, _)) = pointer(header, b"Node:") {
                let value = |key: &[u8]| {
                    let found = pointer(header, key).map(|(value, _)| value);
                    found.filter(|value| !value.is_empty())
                };
                self.nodes.push(Node {
                    name,
                    next: value(b"Next:"),
                    prev: value(b"Prev:").or_else(|| value(b"Previous:")),
                    up: value(b"Up:"),
                    lead: range.start - at,
                    text: base + range.start..base + range.end,
                });
            }
        }
    }

    /// The tag table is needed only for anchors, each listed after its node.
    fn tags(&mut self, table: &[u8]) {
        let mut node = None;
        for line in table.split(|&b| b == b'\n') {
            let Some(quote) = line.iter().position(|&b| b == QUOTE) else {
                continue;
            };
            let (tag, offset) = line.split_at(quote);
            let Some(offset) = string(&offset[1..]).trim().parse::<usize>().ok() else {
                continue;
            };
            if let Some(name) = tag.strip_prefix(b"Node: ") {
                node = Some((string(name), offset));
            } else if let (Some(name), Some((node, start))) = (tag.strip_prefix(b"Ref: "), &node) {
                self.anchors.push(Anchor {
                    name: string(name),
                    node: node.clone(),
                    offset: offset.saturating_sub(*start),
                });
            }
        }
    }

    /// The name that goes in parentheses: "tea" for tea.info.
    pub fn short_name(&self) -> &str {
        let file = &self.file;
        [".info", "-info", ".inf"]
            .into_iter()
            .find_map(|suffix| file.strip_suffix(suffix))
            .unwrap_or(file)
    }

    /// The node with a name, and the place in its page that an anchor means.
    pub fn locate(&self, name: &str) -> Option<(usize, usize)> {
        let named = |name: &str| self.nodes.iter().position(|node| node.name == name);
        if let Some(node) = named(name) {
            return Some((node, 0));
        }
        let anchor = self.anchors.iter().find(|anchor| anchor.name == name)?;
        let node = named(&anchor.node)?;
        let page = self.page(node);
        let skipped = self.nodes[node].lead + page.hidden;
        let place = anchor.offset.saturating_sub(skipped).min(page.text.len());
        Some((node, place))
    }

    pub fn top(&self) -> usize {
        let top = |node: &Node| node.name.eq_ignore_ascii_case("Top");
        self.nodes.iter().position(top).unwrap_or(0)
    }

    /// The node as it is in the file, without the marks for programs.
    pub fn printed(&self, node: usize) -> Vec<u8> {
        clean(&self.text[self.nodes[node].text.clone()]).0
    }

    pub fn page(&self, node: usize) -> Page {
        let (text, index) = clean(&self.text[self.nodes[node].text.clone()]);
        Page::new(text, index)
    }
}

impl Page {
    /// A page from a node's text. The header shows from its first pointer on;
    /// the mode line has the file and the node.
    pub fn new(mut text: Vec<u8>, index: bool) -> Self {
        let header = &text[..line_end(&text, 0)];
        let hidden = [&b"Next:"[..], b"Prev:", b"Previous:", b"Up:"]
            .iter()
            .filter_map(|key| pointer(header, key))
            .map(|(_, at)| at)
            .min()
            .unwrap_or(0);
        text.drain(..hidden);
        let body = line_end(&text, 0);
        let references = references(&text, body);
        Self {
            text,
            body,
            hidden,
            references,
            index,
        }
    }

    pub fn menu(&self) -> impl Iterator<Item = &Reference> {
        self.references.iter().filter(|r| r.menu)
    }
}

/// Take out the marks between NUL backspace [ and NUL backspace ]. One says
/// that a node is an index. An image leaves its text.
fn clean(text: &[u8]) -> (Vec<u8>, bool) {
    let mut out = Vec::with_capacity(text.len());
    let mut index = false;
    let mut rest = text;
    while let Some(at) = find(rest, b"\0\x08[") {
        let mark = &rest[at + 3..];
        let Some(end) = find(mark, b"\0\x08]") else {
            break;
        };
        out.extend_from_slice(&rest[..at]);
        index |= mark[..end].starts_with(b"index");
        if let Some(from) = find(&mark[..end], b"text=\"") {
            let mut value = mark[from + 6..end].iter();
            while let Some(&b) = value.next() {
                match b {
                    b'"' => break,
                    b'\\' => out.extend(value.next()),
                    _ => out.push(b),
                }
            }
        }
        rest = &mark[end + 3..];
    }
    out.extend_from_slice(rest);
    (out, index)
}

/// One line of words, for a label or a target that is on several.
fn joined(bytes: &[u8]) -> String {
    let words = bytes
        .split(u8::is_ascii_whitespace)
        .filter(|w| !w.is_empty());
    string(&words.collect::<Vec<_>>().join(&b' '))
}

/// Read a label and a target after the star. In a menu, both end with the line.
fn reference(text: &[u8], menu: bool) -> Option<(String, String, Option<usize>)> {
    let label;
    let mut rest;
    if let Some(quoted) = text.strip_prefix(&[QUOTE]) {
        let end = quoted.iter().position(|&b| b == QUOTE)?;
        label = joined(&quoted[..end]);
        rest = quoted[end + 1..].strip_prefix(b":")?;
    } else {
        // A name in a program can have colons of its own.
        let ends = |i: usize| match (text[i], text.get(i + 1)) {
            (b':', None) => true,
            (b':', Some(b':')) => text
                .get(i + 2)
                .is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_' && *b != b'~'),
            (b':', Some(b)) => b.is_ascii_whitespace(),
            _ => false,
        };
        let limit = if menu {
            line_end(text, 0)
        } else {
            text.len().min(1000)
        };
        let colon = (0..limit).find(|&i| ends(i))?;
        label = joined(&text[..colon]);
        rest = &text[colon + 1..];
    }
    if label.is_empty() {
        return None;
    }
    if rest.first() == Some(&b':') {
        return Some((label.clone(), label, None));
    }
    rest = rest.trim_ascii_start();
    let mut target = String::new();
    if rest.first() == Some(&b'(') {
        let end = rest.iter().position(|&b| b == b')')? + 1;
        target = string(&rest[..end]);
        rest = &rest[end..];
    }
    let end;
    if let Some(quoted) = rest.strip_prefix(&[QUOTE]) {
        let close = quoted.iter().position(|&b| b == QUOTE)?;
        target += &joined(&quoted[..close]);
        end = close + 2;
    } else {
        let stops = |i: usize| match rest[i] {
            b',' | b'\t' => true,
            b'\n' => menu,
            b'.' => rest
                .get(i + 1)
                .is_none_or(|b| b.is_ascii_whitespace() || *b == b')'),
            _ => false,
        };
        end = (0..rest.len()).find(|&i| stops(i)).unwrap_or(rest.len());
        target += &joined(&rest[..end]);
    }
    let after = rest[end..].strip_prefix(b".").unwrap_or(&rest[end..]);
    let line = after
        .trim_ascii_start()
        .strip_prefix(b"(line")
        .and_then(|n| {
            let close = n.iter().position(|&b| b == b')')?;
            string(&n[..close]).trim().parse().ok()
        });
    Some((label, target, line))
}

fn references(text: &[u8], body: usize) -> Vec<Reference> {
    let mut found = Vec::new();
    let mut in_menu = false;
    let mut at = body;
    while at < text.len() {
        let end = line_end(text, at);
        let line = &text[at..end];
        let mut add = |start: usize, from: usize, menu: bool| {
            if let Some((label, target, line)) = reference(&text[from..], menu) {
                found.push(Reference {
                    menu,
                    label,
                    target,
                    line,
                    start,
                });
            }
        };
        if line.len() >= 7 && line[..7].eq_ignore_ascii_case(b"* Menu:") {
            in_menu = true;
        } else {
            if in_menu && line.starts_with(b"* ") {
                add(at, at + 2, true);
            }
            for i in 0..line.len().saturating_sub(5) {
                if line[i..i + 5].eq_ignore_ascii_case(b"*note")
                    && line[i + 5].is_ascii_whitespace()
                {
                    add(at + i, at + i + 6, false);
                }
            }
        }
        at = end;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(text: &str) -> Vec<(bool, String, String, Option<usize>)> {
        references(text.as_bytes(), 0)
            .into_iter()
            .map(|r| (r.menu, r.label, r.target, r.line))
            .collect()
    }
    fn one(
        menu: bool,
        label: &str,
        target: &str,
        line: Option<usize>,
    ) -> (bool, String, String, Option<usize>) {
        (menu, label.into(), target.into(), line)
    }

    #[test]
    fn menus_and_notes() {
        let text = "* Not::  a menu yet\n* Menu:\n\n* A b::   Text.\n* C: (file)Node d.  Text\n\
                    * std::foo: Bar.       (line 12)\n* long entry here:\n     Node 1.2.\n     (line  7)\n\
                    * \x7fa: b\x7f: \x7fc. d\x7f.\n* E: F\nSee *note G\n  h::, and *Note i: J k. *note l: (m).\n*notes x::\n";
        assert_eq!(
            all(text),
            [
                one(true, "A b", "A b", None),
                one(true, "C", "(file)Node d", None),
                one(true, "std::foo", "Bar", Some(12)),
                one(true, "long entry here", "Node 1.2", Some(7)),
                one(true, "a: b", "c. d", None),
                one(true, "E", "F", None),
                one(false, "G h", "G h", None),
                one(false, "i", "J k", None),
                one(false, "l", "(m)", None),
            ]
        );
    }

    #[test]
    fn nodes_and_pointers() {
        let text = "x\n\x1f\nFile: f,  Node: Top,  Next: \x7fA, b\x7f,  Up: (dir)\n\nHi\n\x0c\n\
                    \x1f\x0c\nFile: f, Node: A, b\n\x1f not a separator\n\x1f\nTag Table:\nNode: Top\x7f2\nRef: spot\x7f52\n\
                    \x1f\nEnd Tag Table\n";
        let manual = Manual::new("d/f.info".into(), "f.info".into(), text.into());
        let names: Vec<_> = manual.nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["Top", "A"]);
        assert_eq!(manual.nodes[0].next.as_deref(), Some("A, b"));
        assert_eq!(manual.nodes[0].prev, None);
        assert_eq!(manual.short_name(), "f");
        let page = manual.page(0);
        assert!(page.text.starts_with(b"Next: "));
        let (node, place) = manual.locate("spot").unwrap();
        assert_eq!(node, 0);
        assert_eq!(&page.text[place..place + 2], b"Hi");
        assert!(manual.locate("no").is_none());
    }

    #[test]
    fn marks_are_not_shown() {
        assert_eq!(clean(b"a\0\x08[index\0\x08]\nb"), (b"a\nb".to_vec(), true));
        let image = b"a \0\x08[image src=\"x.png\" text=\"b \\\"c\\\"\"\0\x08] d";
        assert_eq!(clean(image), (b"a b \"c\" d".to_vec(), false));
        assert_eq!(clean(b"a\0\x08[x"), (b"a\0\x08[x".to_vec(), false));
    }
}
