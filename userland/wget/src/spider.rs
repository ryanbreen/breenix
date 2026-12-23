//! Breadth-first traversal of the site named by one input URL.
//!
//! No fixed count ends a walk. A queued link keeps the reference as the page
//! spelled it and shares the page's URL, and a visited URL keeps 16 bytes, so
//! memory grows in proportion to the pages read. The user bounds those with
//! --quota and --level.
use super::*;
use bu_walk::matches_bytes;
use links::Links;
use std::{
    collections::{hash_map::RandomState, HashMap, HashSet, VecDeque},
    hash::BuildHasher,
    rc::Rc,
};

struct Link {
    base: Rc<Url>,
    reference: Box<[u8]>,
    depth: usize,
}

/// What this walk knows about a file it saved.
#[derive(Clone, Copy, Default)]
struct Saved {
    /// The whole file is a page of this walk.
    page: bool,
    /// A page that shares its name with a directory, stored inside it.
    nested: bool,
}

pub(super) struct Walk {
    root: Url,
    /// The same host over HTTPS, once a redirect has led there.
    secure: Option<Url>,
    seen: HashSet<[u64; 2]>,
    keys: [RandomState; 2],
    pending: VecDeque<Link>,
    saved: HashMap<(u64, u64), Saved>,
    pub robots: Option<Vec<u8>>,
    /// The robots.txt of other hosts, by origin, for -H.
    pub others: HashMap<Vec<u8>, Vec<u8>>,
    pub auth: auth::Auth,
}
impl Walk {
    pub fn new(root: Url, login: Option<auth::Login>) -> Self {
        let mut walk = Self {
            root: root.clone(),
            secure: None,
            seen: HashSet::new(),
            keys: Default::default(),
            pending: VecDeque::new(),
            saved: HashMap::new(),
            robots: None,
            others: HashMap::new(),
            auth: auth::Auth::new(root.clone(), login),
        };
        walk.visit(&root);
        walk.pending.push_back(Link {
            base: Rc::new(root),
            reference: Box::default(),
            depth: 0,
        });
        walk
    }
    pub fn next(&mut self) -> Option<(Url, usize)> {
        while let Some(link) = self.pending.pop_front() {
            // enqueue admits only references that resolve.
            if let Ok(url) = link.base.resolve(&link.reference) {
                return Some((url, link.depth));
            }
        }
        None
    }
    /// Whether the URL is new. Two keyed hashes stand for it: a site cannot
    /// choose URLs that collide, and 128 bits leave chance no room.
    fn visit(&mut self, url: &Url) -> bool {
        let id = [0, 1].map(|i| self.keys[i].hash_one(url));
        self.seen.insert(id)
    }
    pub fn descend(&self, opt: &Options, depth: usize) -> bool {
        opt.recursive
            && match opt.level {
                None => depth < 5,
                Some(0) => true,
                Some(level) => depth < level,
            }
    }
    /// Whether a page at this depth is read for links. -p always wants what
    /// a page needs.
    pub fn reads(&self, opt: &Options, depth: usize) -> bool {
        opt.requisites || self.descend(opt, depth)
    }
    /// Whether the URL is on the server that the walk began at.
    pub fn home(&self, url: &Url, no_parent: bool) -> bool {
        self.root.allows(url, no_parent)
            || self
                .secure
                .as_ref()
                .is_some_and(|root| root.allows(url, no_parent))
    }
    pub fn enqueue(
        &mut self,
        base: &Rc<Url>,
        reference: &[u8],
        depth: usize,
        opt: &Options,
    ) -> Result<()> {
        let Ok(url) = base.resolve(reference) else {
            return Ok(());
        };
        let home = self.home(&url, false);
        let near = if home {
            self.home(&url, opt.no_parent)
        } else {
            opt.span && url.scheme != Scheme::Ftp
        };
        let relative = !reference.starts_with(b"/") && !reference.windows(3).any(|w| w == b"://");
        // An unwanted page can still lead to wanted files.
        let useful = wants(opt, &url) || leads(&url) && self.reads(opt, depth + 1);
        if !near || opt.relative && !relative || !follows(opt, &url) || !useful {
            return Ok(());
        }
        let full = |_| io::Error::other("not enough memory to follow more links");
        self.seen.try_reserve(1).map_err(full)?;
        self.pending.try_reserve(1).map_err(full)?;
        if self.visit(&url)
            && !self
                .robots
                .as_deref()
                .is_some_and(|rules| home && blocked(rules, url.path()))
        {
            self.pending.push_back(Link {
                base: base.clone(),
                reference: reference.into(),
                depth: depth + 1,
            });
        }
        Ok(())
    }
    /// Queue the links of a page read from `page`.
    pub fn follow(&mut self, page: &Url, links: Links, depth: usize, opt: &Options) -> Result<()> {
        // A site that moved to HTTPS often still writes http:// links. Accept
        // the origin the user gave and the one its redirect led to.
        if self.secure.is_none()
            && self.root.scheme == Scheme::Http
            && page.scheme == Scheme::Https
            && self.root.host == page.host
        {
            let mut root = self.root.clone();
            root.scheme = page.scheme;
            root.port = page.port;
            self.secure = Some(root);
        }
        if depth == 0 {
            self.visit(page);
        }
        let base = links.base.and_then(|base| page.resolve(&base).ok());
        let base = Rc::new(base.unwrap_or_else(|| page.clone()));
        let all = !opt.requisites || self.descend(opt, depth);
        for (link, mark) in links.found.iter().zip(&links.marks) {
            if all || mark.real && mark.inline {
                self.enqueue(&base, link, depth, opt)?;
            }
        }
        Ok(())
    }
    /// Remember a file once its transfer ended, complete or not. `page` says
    /// that the transfer wrote the file or found it up to date.
    pub fn record(&mut self, file: &File, page: bool, nested: bool) -> Result<()> {
        let saved = self.saved.entry(identity(file)?).or_default();
        saved.page |= page;
        saved.nested = nested;
        Ok(())
    }
    /// Whether this walk saved the file, and so has read its links.
    pub fn saved(&self, file: &File) -> Result<bool> {
        Ok(self.saved.contains_key(&identity(file)?))
    }
    /// Whether another page of this walk needs the file kept as it is. Plain
    /// pages with one local name replace each other, as `/` and `/index.html`
    /// do. A nested page and the directory's own index can differ.
    pub fn holds(&self, file: &File, nested: bool) -> Result<bool> {
        Ok(self
            .saved
            .get(&identity(file)?)
            .is_some_and(|saved| nested || saved.nested))
    }
    /// A directory needs the name of a page this walk saved. Turn the page
    /// into the directory's index.html. Leave other files alone.
    pub fn make_room(&mut self, parent: &Option<File>, name: &OsStr) -> Result<()> {
        let page = entry(parent, name);
        let id = identity(&page.open_read_nofollow()?)?;
        let Some(saved) = self.saved.get_mut(&id).filter(|saved| saved.page) else {
            return Err(io::Error::other(
                "a file that is not a page of this download has the name of a directory",
            ));
        };
        let mut aside = OsString::new();
        for index in 0.. {
            aside = format!(".wget-{}-{index}", std::process::id()).into();
            match page.publish(&entry(parent, &aside), false) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                result => {
                    result?;
                    break;
                }
            }
        }
        let aside = entry(parent, &aside);
        let made = page.create_directory(0o777);
        let empty = made.is_ok();
        let moved = made.and_then(|()| {
            let directory = Some(page.open_component(false)?);
            aside.publish(&entry(&directory, OsStr::new("index.html")), false)
        });
        if moved.is_err() {
            // Put the page back under its own name.
            if empty {
                let _ = page.remove(true);
            }
            let _ = aside.publish(&page, false);
        }
        saved.nested = true;
        moved
    }
    #[cfg(test)]
    pub fn queue(&self) -> Vec<Url> {
        self.pending
            .iter()
            .map(|link| link.base.resolve(&link.reference).unwrap())
            .collect()
    }
}
pub fn identity(file: &File) -> Result<(u64, u64)> {
    let meta = file.metadata()?;
    Ok((meta.dev(), meta.ino()))
}
/// Whether -I, -X, -D, and --exclude-domains let the walk go to a URL.
fn follows(opt: &Options, url: &Url) -> bool {
    let host = |domain: &Vec<u8>| {
        let domain = domain
            .strip_prefix(b".")
            .unwrap_or(domain)
            .to_ascii_lowercase();
        let rest = url.host.strip_suffix(&domain[..]);
        rest.is_some_and(|rest| rest.is_empty() || rest.ends_with(b"."))
    };
    let path = url::decode(url.dir());
    let path = path.strip_suffix(b"/").unwrap_or(&path);
    // A plain name covers what is below it. A pattern stands for whole
    // directories, one part at a time.
    let inside = |name: &Vec<u8>| {
        let name = name.strip_prefix(b"/").unwrap_or(name);
        let name = [b"/", name.strip_suffix(b"/").unwrap_or(name)].concat();
        let name = name.strip_suffix(b"/").unwrap_or(&name);
        if wild(name) {
            let (names, parts) = (name.split(|b| *b == b'/'), path.split(|b| *b == b'/'));
            names.clone().count() == parts.clone().count()
                && names.zip(parts).all(|(n, p)| matches_bytes(n, p, false))
        } else {
            path.strip_prefix(name)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(b"/"))
        }
    };
    (opt.domains.is_empty() || opt.domains.iter().any(host))
        && !opt.other_domains.iter().any(host)
        && (opt.include.is_empty() || opt.include.iter().any(inside))
        && !opt.exclude.iter().any(inside)
}
fn wild(name: &[u8]) -> bool {
    name.iter().any(|b| b"*?[".contains(b))
}
fn last(url: &Url) -> &[u8] {
    &url.path()[url.dir().len()..]
}
/// Whether -A and -R keep a file. Each entry is a suffix, or a pattern for
/// the whole name. The query is not a part of the name.
pub(super) fn wants(opt: &Options, url: &Url) -> bool {
    let name = match last(url) {
        b"" => b"index.html".to_vec(),
        name => url::decode(name),
    };
    let fits = |entry: &Vec<u8>| {
        if wild(entry) {
            matches_bytes(entry, &name, false)
        } else {
            name.ends_with(entry)
        }
    };
    (opt.accept.is_empty() || opt.accept.iter().any(fits)) && !opt.reject.iter().any(fits)
}
/// Whether the name says that the URL has links.
fn leads(url: &Url) -> bool {
    let name = last(url).to_ascii_lowercase();
    name.is_empty() || name.ends_with(b".html") || name.ends_with(b".htm")
}
pub(super) fn blocked(rules: &[u8], path: &[u8]) -> bool {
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
