//! Make saved pages usable without the network (-k): a link to a saved file
//! becomes a relative path, and any other a whole URL.
use super::*;
use links::{Links, Mark};
use std::{collections::HashMap, rc::Rc};

/// A saved file, by its directories below the -P directory and its name.
#[derive(Clone, PartialEq)]
pub(super) struct Place {
    pub dirs: Vec<OsString>,
    pub name: OsString,
}
impl Place {
    /// The directory of the file, without following a symbolic link in it.
    fn parent(&self, opt: &Options) -> Result<Option<File>> {
        let mut parent = root(opt)?;
        for dir in &self.dirs {
            parent = Some(entry(&parent, dir).open_component(false)?);
        }
        Ok(parent)
    }
    /// A page can have moved into a directory that later took its name.
    fn settle(&mut self, opt: &Options) -> Result<()> {
        let parent = self.parent(opt)?;
        if entry(&parent, &self.name).open_component(false).is_ok() {
            self.dirs
                .push(std::mem::replace(&mut self.name, "index.html".into()));
        }
        Ok(())
    }
    /// The way here from a file in `from`, quoted for a URL.
    fn from(&self, from: &[OsString], opt: &Options) -> Vec<u8> {
        let shared = from.iter().zip(&self.dirs).take_while(|(a, b)| a == b);
        let shared = shared.count();
        let mut out = b"../".repeat(from.len() - shared);
        for part in self.dirs[shared..].iter().chain([&self.name]) {
            if !out.is_empty() && !out.ends_with(b"/") {
                out.push(b'/');
            }
            for &b in part.as_bytes() {
                match b {
                    // GNU leaves the mark of a query alone unless -E also
                    // changed the name.
                    b'?' if !opt.adjust => out.push(b),
                    b'%' | b'#' | b'?' | b'\\' | b'(' | b')' => quote(&mut out, b),
                    _ if b.is_ascii_graphic() => out.push(b),
                    _ => quote(&mut out, b),
                }
            }
        }
        if split(&out, b'/').0.contains(&b':') {
            // A colon in the first part would read as a scheme.
            out.splice(..0, *b"./");
        }
        out
    }
}
fn quote(out: &mut Vec<u8>, byte: u8) {
    out.extend(format!("%{byte:02X}").bytes())
}

/// A page to convert, and the URL that its links start from.
struct Page {
    url: Url,
    place: Rc<Place>,
    css: bool,
}

#[derive(Default)]
pub(super) struct Saved {
    files: HashMap<Vec<u8>, Rc<Place>>,
    pages: Vec<Page>,
}
fn key(url: &Url) -> Vec<u8> {
    let port = url.port.to_be_bytes();
    [&url.host[..], &port, &url.target].concat()
}
impl Saved {
    /// Note a file for the URLs that lead to it. `css` tells the kind of a
    /// page that needs converting.
    pub fn add(&mut self, asked: &Url, last: &Url, place: Place, css: Option<bool>) {
        let place = Rc::new(place);
        for url in [asked, last] {
            self.files.insert(key(url), place.clone());
        }
        if let Some(css) = css {
            // A page that arrives again replaces the earlier copy.
            self.pages.retain(|page| page.place != place);
            self.pages.push(Page {
                url: last.clone(),
                place,
                css,
            });
        }
    }

    /// Convert every page, and return how many there were.
    pub fn convert(mut self, opt: &Options) -> Result<usize> {
        let mut settled = Vec::new();
        for place in self.files.values_mut() {
            let mut new = Place::clone(place);
            if opt.output.is_none() {
                new.settle(opt)?;
            }
            if new != **place {
                settled.push((place.clone(), Rc::new(new)));
            }
        }
        for (old, new) in settled {
            let places = self.files.values_mut();
            for place in places.chain(self.pages.iter_mut().map(|page| &mut page.place)) {
                if *place == old {
                    *place = new.clone();
                }
            }
        }
        let mut count = 0;
        for page in &self.pages {
            count += usize::from(self.rewrite(page, opt)?);
        }
        Ok(count)
    }

    fn rewrite(&self, page: &Page, opt: &Options) -> Result<bool> {
        let parent = page.place.parent(opt)?;
        let own = entry(&parent, &page.place.name);
        let mut text = Vec::new();
        let mut old = own.open_read_nofollow()?;
        old.read_to_end(&mut text)?;
        let meta = old.metadata()?;
        let mut links = if page.css {
            Links::css()
        } else {
            Links::default()
        };
        links.write_all(&text)?;
        links.finish();
        if links.found.is_empty() {
            return Ok(false);
        }
        let new = self.text(page, &text, &links, opt);
        let mut file = if opt.backup {
            let mut name = page.place.name.clone();
            name.push(".orig");
            own.publish(&entry(&parent, &name), true)?;
            own.create_new(0o666)?
        } else {
            let file = own.open_write_nofollow()?;
            file.set_len(0)?;
            file
        };
        file.write_all(&new)?;
        // -N compares this time with the server's.
        file.set_modified(meta.modified()?)?;
        Ok(true)
    }

    fn text(&self, page: &Page, text: &[u8], links: &Links, opt: &Options) -> Vec<u8> {
        let base = links.base.as_ref().and_then(|b| page.url.resolve(b).ok());
        let base = base.as_ref().unwrap_or(&page.url);
        let mut changes: Vec<(&Mark, Vec<u8>)> = Vec::new();
        let marked = links.found.iter().zip(&links.marks);
        for (link, mark) in marked.filter(|(_, mark)| mark.real) {
            if let Some(new) = self.link(base, link, &page.place.dirs, opt) {
                changes.push((mark, new));
            }
        }
        if let Some(mark) = &links.base_mark {
            // The links no longer start from it.
            changes.push((mark, Vec::new()));
        }
        changes.sort_by_key(|(mark, _)| mark.start);
        let mut out = Vec::with_capacity(text.len());
        let mut at = 0;
        for (mark, new) in changes {
            out.extend(&text[at..mark.start]);
            let new = if mark.css { new } else { escape(&new) };
            if mark.quoted || mark.css {
                out.extend(new);
            } else {
                out.extend([b"\"", &new[..], b"\""].concat());
            }
            at = mark.end;
        }
        out.extend(&text[at..]);
        out
    }

    /// What a link becomes, or None to leave it.
    fn link(&self, base: &Url, link: &[u8], dirs: &[OsString], opt: &Options) -> Option<Vec<u8>> {
        let url = base.resolve(link).ok()?;
        let fragment = link.iter().position(|b| *b == b'#');
        let fragment = fragment.map_or(&b""[..], |at| &link[at..]);
        let mut new = match self.files.get(&key(&url)) {
            Some(place) => place.from(dirs, opt),
            None if link.windows(3).any(|w| w == b"://") => return None,
            None => {
                let scheme: &[u8] = match url.scheme {
                    Scheme::Http => b"http://",
                    Scheme::Https => b"https://",
                    Scheme::Ftp => b"ftp://",
                };
                [scheme, &url.authority, &url.target].concat()
            }
        };
        new.extend(fragment);
        Some(new)
    }
}

/// Text for the inside of a quoted attribute.
fn escape(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for &b in text {
        match b {
            b'&' => out.extend(b"&amp;"),
            b'"' => out.extend(b"&quot;"),
            b'\'' => out.extend(b"&#39;"),
            b'<' => out.extend(b"&lt;"),
            b'>' => out.extend(b"&gt;"),
            _ => out.push(b),
        }
    }
    out
}
