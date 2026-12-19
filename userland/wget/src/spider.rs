//! Bounded breadth-first traversal, with a single origin per input URL.
use super::*;
use std::collections::{HashSet, VecDeque};

pub(super) struct Walk {
    root: Url,
    seen: HashSet<Url>,
    pub pending: VecDeque<(Url, usize)>,
    budget: usize,
    pub robots: Option<Vec<u8>>,
}
impl Walk {
    pub fn new(root: Url) -> Self {
        Self {
            root: root.clone(),
            seen: HashSet::from([root.clone()]),
            pending: VecDeque::from([(root, 0)]),
            budget: 4 * 1024 * 1024,
            robots: None,
        }
    }
    pub fn descend(&self, opt: &Options, depth: usize) -> bool {
        opt.recursive && (depth < 5 || opt.mirror)
    }
    pub fn enqueue(&mut self, url: Url, depth: usize, opt: &Options) -> Result<()> {
        if !self.root.allows(&url, opt.no_parent) || self.seen.contains(&url) {
            return Ok(());
        }
        let size = url.target.len()
            + url.authority.len()
            + url.host.len()
            + url.login.as_ref().map_or(0, Vec::len);
        if self.seen.len() >= 4096 || size > self.budget {
            return Err(io::Error::other("recursive URL limit exceeded"));
        }
        self.budget -= size;
        if self
            .robots
            .as_deref()
            .is_some_and(|rules| blocked(rules, url.path()))
        {
            self.seen.insert(url);
            return Ok(());
        }
        self.seen.insert(url.clone());
        self.pending.push_back((url, depth + 1));
        Ok(())
    }
    pub fn scan(&mut self, base: &Url, page: &[u8], depth: usize, opt: &Options) -> Result<()> {
        if depth == 0
            && self.root.scheme == Scheme::Http
            && base.scheme == Scheme::Https
            && self.root.host == base.host
        {
            self.root.scheme = base.scheme;
            self.root.port = base.port;
            self.seen.insert(base.clone());
        }
        let document = self.references(base, page, depth, opt, true)?;
        self.references(document.as_ref().unwrap_or(base), page, depth, opt, false)?;
        Ok(())
    }
    fn references(
        &mut self,
        base: &Url,
        mut page: &[u8],
        depth: usize,
        opt: &Options,
        find_base: bool,
    ) -> Result<Option<Url>> {
        let mut in_base = false;
        // Common HTML links and embedded CSS url(...) references. Preserve octets.
        while !page.is_empty() {
            if page[0] == b'<' {
                in_base = page
                    .get(1..5)
                    .is_some_and(|tag| tag.eq_ignore_ascii_case(b"base"))
                    && page.get(5).is_some_and(u8::is_ascii_whitespace);
            } else if page[0] == b'>' {
                in_base = false;
            }
            let start = page;
            let n = page
                .iter()
                .take_while(|b| b.is_ascii_alphanumeric() || **b == b'-')
                .count();
            let key = &page[..n];
            page = &page[n..];
            let css = key.eq_ignore_ascii_case(b"url");
            if !css && !key.eq_ignore_ascii_case(b"href") && !key.eq_ignore_ascii_case(b"src") {
                if n == 0 {
                    page = &start[1..]
                }
                continue;
            }
            let Some(tail) = page
                .trim_ascii_start()
                .strip_prefix(if css { b"(" } else { b"=" })
            else {
                continue;
            };
            page = tail.trim_ascii_start();
            let delim = page.first().copied().filter(|b| matches!(b, 39 | 34));
            if delim.is_some() {
                page = &page[1..]
            }
            let end = page
                .iter()
                .position(|b| match delim {
                    Some(q) => *b == q,
                    None => b.is_ascii_whitespace() || *b == b'>' || css && *b == b')',
                })
                .unwrap_or(page.len());
            let value = page[..end].trim_ascii();
            page = &page[end..];
            if find_base != (in_base && key.eq_ignore_ascii_case(b"href")) {
                continue;
            }
            if value.is_empty() || value.len() > 8192 || value.starts_with(b"#") {
                continue;
            }
            let mut raw = Vec::new();
            let mut rest = value;
            while !rest.is_empty() {
                if let Some(t) = rest.strip_prefix(b"&amp;") {
                    raw.push(b'&');
                    rest = t
                } else {
                    raw.push(rest[0]);
                    rest = &rest[1..]
                }
            }
            if find_base {
                return Ok(base.resolve(&raw).ok());
            }
            if let Ok(next) = base.resolve(&raw) {
                self.enqueue(next, depth, opt)?
            }
        }
        Ok(None)
    }
}
fn blocked(rules: &[u8], path: &[u8]) -> bool {
    let specific = rules.split(|b| *b == 10).any(|line| {
        let (key, value) = split(split(line, b'#').0, b':');
        key.trim_ascii().eq_ignore_ascii_case(b"user-agent")
            && value.trim_ascii().eq_ignore_ascii_case(b"Wget")
    });
    let mut active = false;
    let mut directives = false;
    let mut longest = 0;
    let mut deny = false;
    for line in rules.split(|b| *b == 10) {
        let (key, value) = split(split(line, b'#').0, b':');
        let key = key.trim_ascii();
        let value = value.trim_ascii();
        if key.eq_ignore_ascii_case(b"user-agent") {
            if directives {
                active = false;
                directives = false
            }
            active |= !specific && value == b"*" || value.eq_ignore_ascii_case(b"Wget");
        } else if active
            && (key.eq_ignore_ascii_case(b"allow") || key.eq_ignore_ascii_case(b"disallow"))
        {
            directives = true;
            let prefix = value.strip_suffix(b"*").unwrap_or(value);
            let disallow = key.eq_ignore_ascii_case(b"disallow");
            if !value.is_empty()
                && path.starts_with(prefix)
                && (prefix.len() > longest || prefix.len() == longest && !disallow)
            {
                longest = prefix.len();
                deny = disallow;
            }
        }
    }
    deny
}
