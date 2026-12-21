use super::*;
use bu_http::Response;
use links::Links;
use spider::Walk;
use std::io::ErrorKind::{InvalidData, NotFound, PermissionDenied};

type Body = BufReader<Box<dyn Read>>;

/// One request and reply. A 401 is answered here when the walk's login
/// applies, so callers see the reply to an authorized request.
fn exchange(
    url: &Url,
    opt: &Options,
    auth: &mut auth::Auth,
    offset: u64,
    since: Option<&str>,
    head: bool,
    post: Option<&[u8]>,
) -> Result<(Response, Body)> {
    for answers in 0.. {
        let credentials = auth.field(url, head);
        let (reply, input) = send(
            url,
            opt,
            (offset, since),
            head,
            credentials.as_deref(),
            post,
        )?;
        if reply.status != 401 {
            return Ok((reply, input));
        }
        auth.answer(url, &reply, answers)?;
    }
    unreachable!("a refused login ends the loop")
}

fn send(
    url: &Url,
    opt: &Options,
    (offset, since): (u64, Option<&str>),
    head: bool,
    credentials: Option<&[u8]>,
    post: Option<&[u8]>,
) -> Result<(Response, Body)> {
    let tcp = connect(url)?;
    let request = |stream: &mut dyn Write| {
        let (host, target) = (&url.authority, &url.target);
        match post.filter(|_| !head) {
            Some(body) => bu_http::post(stream, host, target, credentials, body),
            None => bu_http::request(stream, host, target, head, offset, since, credentials),
        }
    };
    let stream: Box<dyn Read> = if url.scheme == Scheme::Https {
        if opt.insecure && !opt.quiet {
            eprintln!("wget: WARNING: server identity checking is disabled")
        }
        let mut tls = bu_tls::Client::connect(tcp, &url.host, !opt.insecure)
            .map_err(|e| io::Error::new(PermissionDenied, e))?;
        request(&mut tls)?;
        Box::new(tls)
    } else {
        request(&mut &tcp)?;
        Box::new(tcp)
    };
    let mut input = BufReader::new(stream);
    let reply = if opt.show {
        Response::read(&mut input, head, io::stderr().lock())?
    } else {
        Response::read(&mut input, head, io::sink())?
    };
    Ok((reply, input))
}

struct Limited<W>(W, u64, Option<Links>);
impl<W: Write> Write for Limited<W> {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        if buf.len() as u64 > self.1 {
            return Err(io::Error::new(InvalidData, "response exceeds size limit"));
        }
        self.1 -= buf.len() as u64;
        self.0.write_all(buf)?;
        if let Some(page) = &mut self.2 {
            page.write_all(buf)?;
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> Result<()> {
        self.0.flush()
    }
}
fn limited(reply: Response, mut input: impl BufRead, limit: u64) -> Result<Vec<u8>> {
    let mut out = Limited(Vec::new(), limit, None);
    reply.copy_body(&mut input, &mut out)?;
    Ok(out.0)
}

pub(super) fn robots(base: &Url, opt: &Options, auth: &mut auth::Auth) -> Result<Vec<u8>> {
    let mut url = base.resolve(b"/robots.txt")?;
    for _ in 0..=5 {
        let (reply, input) = match exchange(&url, opt, auth, 0, None, false, None) {
            // RFC 9309 section 2.3.1.3: any 4xx reply means there are no rules.
            Err(e) if auth::is_denied(&e) => return Ok(Vec::new()),
            result => result?,
        };
        match reply.status {
            200 => return limited(reply, input, 512 * 1024),
            301 | 302 | 303 | 307 | 308 => url = redirect(&url, &reply)?,
            400..=499 => return Ok(Vec::new()),
            _ => break,
        }
    }
    Err(io::Error::other("unable to retrieve robots.txt"))
}

fn redirect(url: &Url, reply: &Response) -> Result<Url> {
    let next = url.resolve(
        reply
            .header(b"location")
            .ok_or_else(|| io::Error::new(InvalidData, "missing Location"))?,
    )?;
    if next.scheme == Scheme::Ftp || url.scheme == Scheme::Https && next.scheme != Scheme::Https {
        return Err(io::Error::new(InvalidData, "unsafe redirect"));
    }
    Ok(next)
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Html,
    Css,
    /// No links to follow.
    Other,
}
impl Kind {
    fn links(self) -> Option<Links> {
        match self {
            Self::Html => Some(Links::default()),
            Self::Css => Some(Links::css()),
            Self::Other => None,
        }
    }
}

/// What a reply holds, if it gives a type.
fn page(reply: &Response) -> Option<Kind> {
    let kind = split(reply.header(b"Content-Type")?, b';').0.trim_ascii();
    Some(match kind.to_ascii_lowercase().as_slice() {
        b"text/html" | b"application/xhtml+xml" => Kind::Html,
        b"text/css" => Kind::Css,
        _ => Kind::Other,
    })
}

/// Ask for the type of a file that is complete on disk. Some servers refuse
/// HEAD or leave the type out of its reply (RFC 9110 section 9.3.2), so fall
/// back to the header of a GET and drop the connection. A GET without a type
/// means no links, as in a first download.
fn ask(url: &Url, opt: &Options, auth: &mut auth::Auth) -> Result<Kind> {
    for head in [true, false] {
        match exchange(url, opt, auth, 0, None, head, None) {
            Ok((reply, _)) if (200..300).contains(&reply.status) => match page(&reply) {
                None if head => {}
                kind => return Ok(kind.unwrap_or(Kind::Other)),
            },
            Ok(_) => {}
            Err(_) if head => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other(
        "the server does not give the type of a complete file, so its links were not followed",
    ))
}

fn follow(walk: &mut Walk, url: &Url, mut links: Links, depth: usize, opt: &Options) -> Result<()> {
    links.finish();
    if walk.robots.is_none() {
        walk.robots = Some(robots(url, opt, &mut walk.auth)?)
    }
    walk.follow(url, links, depth, opt)
}

/// A 304 or 416 applies only to the document. Its links still need checks, so
/// read them from the local copy. These replies need not describe the document
/// (RFC 9110 sections 15.4.5 and 15.5.17). `kind` is what the caller knows.
/// Otherwise a suffix such as `.html` decides. For a name such as `about`, ask
/// the server if the file has links to follow.
fn cached(
    target: &Target,
    walk: &mut Walk,
    url: &Url,
    depth: usize,
    opt: &Options,
    kind: Option<Kind>,
) -> Result<()> {
    if !walk.descend(opt, depth) || kind == Some(Kind::Other) {
        return Ok(());
    }
    let name = target.name.as_bytes().to_ascii_lowercase();
    let suffix = |suffix: &[u8]| name.ends_with(suffix);
    let kind = kind.or_else(|| {
        if suffix(b".html") || suffix(b".htm") {
            Some(Kind::Html)
        } else {
            suffix(b".css").then_some(Kind::Css)
        }
    });
    let Some(saved) = &target.file else {
        // With -O the page is somewhere inside the combined file.
        return if kind.is_some() || ask(url, opt, &mut walk.auth)? != Kind::Other {
            Err(io::Error::other(
                "cannot read links back from a combined output file",
            ))
        } else {
            Ok(())
        };
    };
    let mut file = entry(&target.parent, &target.name).open_read_nofollow()?;
    let meta = file.metadata()?;
    let saved = saved.metadata()?;
    if (meta.dev(), meta.ino()) != (saved.dev(), saved.ino()) {
        return Err(io::Error::other("local file changed"));
    }
    let mut scan = |kind: Kind| -> Result<Option<Links>> {
        let Some(mut links) = kind.links() else {
            return Ok(None);
        };
        file.rewind()?;
        io::copy(&mut file, &mut links)?;
        links.finish();
        Ok(Some(links).filter(|links| !links.found.is_empty()))
    };
    let kind = match kind {
        Some(kind) => kind,
        // Do not ask about a file without links. The scan for CSS also takes
        // those in HTML comments.
        None if scan(Kind::Css)?.is_none() => return Ok(()),
        None => ask(url, opt, &mut walk.auth)?,
    };
    match scan(kind)? {
        Some(links) => follow(walk, url, links, depth, opt),
        None => Ok(()),
    }
}
pub(super) fn get(
    job: &mut Job<'_>,
    original: &Url,
    target: &mut Target,
    walk: &mut Walk,
    depth: usize,
) -> Result<()> {
    let opt = job.opt;
    let mut url = original.clone();
    let mut since = target.modified.and_then(format_date);
    let head = opt.spider && !opt.recursive;
    let mut post = opt.post_body()?;
    for _ in 0..=20 {
        let (reply, mut input) = exchange(
            &url,
            opt,
            &mut walk.auth,
            target.offset,
            since.as_deref(),
            head,
            post.as_deref(),
        )?;
        let partial = reply.status == 206;
        match reply.status {
            301 | 302 | 303 | 307 | 308 => {
                // The wget manual: a POST stays a POST after a redirect,
                // except that 303 asks for a GET.
                if reply.status == 303 {
                    post = None
                }
                url = redirect(&url, &reply)?;
                if opt.recursive
                    && opt.output.is_none()
                    && !opt.spider
                    && url.host == original.host
                    && !original.path().ends_with(b"/")
                    && url.path().strip_suffix(b"/") == Some(original.path())
                {
                    let mut local = original.clone();
                    local.target = url.target.clone();
                    *target = Target::new(opt, &local, walk)?;
                    since = target.modified.and_then(format_date);
                }
                continue;
            }
            304 if since.is_some() && target.offset == 0 => {
                return cached(target, walk, &url, depth, opt, None)
            }
            416 if target.offset > 0
                && reply.header(b"Content-Range")
                    == Some(format!("bytes */{}", target.offset).as_bytes()) =>
            {
                return cached(target, walk, &url, depth, opt, None)
            }
            200..=299 => {}
            status => {
                return Err(io::Error::new(
                    NotFound,
                    format!("server returned HTTP {status}"),
                ))
            }
        }
        if head {
            return Ok(());
        }
        let expected = if partial {
            let size = range(
                reply.header(b"Content-Range").unwrap_or_default(),
                target.offset,
            )?;
            if reply.length().is_some_and(|n| n != size) {
                return Err(io::Error::new(
                    InvalidData,
                    "invalid partial content length",
                ));
            }
            Some(size)
        } else {
            None
        };
        let time = reply.header(b"Last-Modified").and_then(http_date);
        if !partial
            && target
                .modified
                .zip(time)
                .is_some_and(|(local, remote)| local >= remote)
            && target
                .file
                .as_ref()
                .is_some_and(|f| f.metadata().is_ok_and(|m| Some(m.len()) == reply.length()))
        {
            return cached(target, walk, &url, depth, opt, page(&reply));
        }
        let kind = page(&reply).filter(|_| walk.descend(opt, depth));
        let mut writer = target.writer(job, partial)?;
        let mut out = Limited(
            &mut writer,
            expected.unwrap_or(u64::MAX),
            kind.filter(|_| !partial).and_then(Kind::links),
        );
        let n = reply.copy_body(&mut input, &mut out)?;
        if expected.is_some_and(|len| len != n) {
            return Err(io::Error::new(InvalidData, "incomplete partial response"));
        }
        let links = out.2;
        writer.flush()?;
        drop(writer);
        job.received = job.received.saturating_add(n);
        target.timestamp(time)?;
        if partial && kind.is_some() {
            return cached(target, walk, &url, depth, opt, kind);
        }
        if let Some(links) = links {
            follow(walk, &url, links, depth, opt)?;
        }
        return Ok(());
    }
    Err(io::Error::new(InvalidData, "too many redirects"))
}
