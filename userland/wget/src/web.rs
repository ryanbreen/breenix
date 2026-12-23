use super::*;
use bu_http::{Paced, Request, Response};
use links::Links;
use spider::Walk;
use std::io::ErrorKind::{InvalidData, NotFound, PermissionDenied, UnexpectedEof};

type Body = BufReader<Box<dyn Read>>;

/// What a request asks for besides the URL.
#[derive(Default)]
struct Ask<'a> {
    offset: u64,
    since: Option<&'a str>,
    head: bool,
    /// The verb and the body of a request that is not a plain GET.
    body: Option<(&'a [u8], Option<&'a [u8]>)>,
}
impl<'a> Ask<'a> {
    fn verb(&self) -> &'a [u8] {
        match self.body {
            _ if self.head => b"HEAD",
            Some((verb, _)) => verb,
            None => b"GET",
        }
    }
}

/// One request and reply. A 401 is answered here when the walk's login
/// applies, so callers see the reply to an authorized request.
fn exchange(
    url: &Url,
    opt: &Options,
    auth: &mut auth::Auth,
    ask: &Ask,
) -> Result<(Response, Body)> {
    for answers in 0.. {
        let request = request(url, opt, auth, ask)?;
        let (reply, input) = send(url, opt, ask, request)?;
        if !opt.no_cookies {
            opt.cookies.jar().store(url, &reply, now());
        }
        if reply.status != 401 {
            return Ok((reply, input));
        }
        auth.answer(url, &reply, answers)?;
    }
    unreachable!("a refused login ends the loop")
}

fn request(url: &Url, opt: &Options, auth: &mut auth::Auth, ask: &Ask) -> Result<Request> {
    let verb = ask.verb();
    let mut request = Request::new(verb, &url.authority, &url.target)?;
    match opt.agent.as_ref().map(|a| a.as_bytes()) {
        Some(b"") => request.remove(b"User-Agent"),
        Some(agent) => request.set(b"User-Agent", agent)?,
        None => {}
    }
    if ask.offset > 0 {
        request.set(b"Range", format!("bytes={}-", ask.offset).as_bytes())?;
    } else if opt.decode {
        request.set(b"Accept-Encoding", b"gzip")?;
    }
    if let Some(since) = ask.since {
        request.set(b"If-Modified-Since", since.as_bytes())?;
    }
    let body = ask.body.and_then(|(_, body)| body).unwrap_or_default();
    if let Some(login) = auth.request_field(url, verb, body) {
        request.set(b"Authorization", &login)?;
    }
    if !opt.no_cookies {
        if let Some(cookies) = opt.cookies.jar().field(url, now()) {
            request.set(b"Cookie", &cookies)?;
        }
    }
    if let Some(page) = &opt.referer {
        request.set(b"Referer", page.as_bytes())?;
    }
    if opt.fresh {
        request.set(b"Cache-Control", b"no-cache")?;
        request.set(b"Pragma", b"no-cache")?;
    }
    if matches!((verb, ask.body), (b"PUT" | b"POST", Some((_, None)))) {
        request.set(b"Content-Length", b"0")?;
    }
    for (name, value) in &opt.headers {
        // Another server gets no secret that is meant for the first one.
        let own = ["authorization", "cookie", "host", "proxy-authorization"];
        let own = own.iter().any(|o| name.eq_ignore_ascii_case(o.as_bytes()));
        if !own || auth.covers(url) {
            request.set(name, value)?;
        }
    }
    Ok(request)
}

fn send(url: &Url, opt: &Options, ask: &Ask, request: Request) -> Result<(Response, Body)> {
    let tcp = connect(opt, url)?;
    let body = ask.body.and_then(|(_, body)| body).filter(|_| !ask.head);
    let stream: Box<dyn Read> = if url.scheme == Scheme::Https {
        if opt.insecure {
            opt.say(format_args!(
                "wget: WARNING: server identity checking is disabled"
            ))
        }
        let mut tls = match opt.authority.as_ref().filter(|_| !opt.insecure) {
            Some(name) => {
                let roots = std::fs::read(name).ok();
                let roots = roots.and_then(|text| bu_tls::Authorities::read(&text));
                let roots = roots.ok_or_else(|| {
                    let name = bu_quote::locale(name);
                    let text = format!("cannot load CA certificates from {name}");
                    io::Error::new(PermissionDenied, text)
                })?;
                bu_tls::Client::connect_trusting(tcp, &url.host, &roots)
            }
            None => bu_tls::Client::connect(tcp, &url.host, !opt.insecure),
        }
        .map_err(|e| io::Error::new(PermissionDenied, e))?;
        request.send(&mut tls, body)?;
        Box::new(tls)
    } else {
        request.send(&tcp, body)?;
        Box::new(tcp)
    };
    let mut input = BufReader::new(stream);
    if input.fill_buf()?.is_empty() {
        return Err(io::Error::new(UnexpectedEof, "No data received."));
    }
    let head = ask.verb() == b"HEAD";
    let reply = if opt.show {
        Response::read(&mut input, head, opt.messages.writer())?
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
        let (reply, input) = match exchange(&url, opt, auth, &Ask::default()) {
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

/// Whether robots.txt lets a walk that spans hosts take a URL from another
/// one. Links on the first host are checked as they are found.
pub(super) fn welcome(url: &Url, opt: &Options, walk: &mut Walk) -> Result<bool> {
    if walk.home(url, false) {
        return Ok(true);
    }
    let origin = [&url.authority[..], &url.port.to_be_bytes()].concat();
    if !walk.others.contains_key(&origin) {
        let rules = robots(url, opt, &mut walk.auth)?;
        walk.others.insert(origin.clone(), rules);
    }
    Ok(!spider::blocked(&walk.others[&origin], url.path()))
}

/// A file that -nc keeps. Its links still count. `reply` is the one that gave
/// the file its name, if there was one.
pub(super) fn keep(
    job: &mut Job<'_>,
    url: &Url,
    target: &Target,
    walk: &mut Walk,
    depth: usize,
    reply: Option<&Response>,
) -> Result<()> {
    let opt = job.opt;
    if !opt.terse {
        let name = bu_quote::locale(&target.name);
        opt.say(format_args!("File {name} already there; not retrieving.\n"));
    }
    job.done = Some(Done {
        url: url.clone(),
        size: 0,
        total: None,
        css: None,
    });
    // Only listings lead on from FTP.
    if url.scheme != Scheme::Ftp {
        cached(target, walk, url, depth, opt, reply.and_then(page))?;
    }
    job.finish(url, target, 0)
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

/// What the suffix of a name says about a file.
fn named(name: &OsStr) -> Option<Kind> {
    let name = name.as_bytes().to_ascii_lowercase();
    if name.ends_with(b".html") || name.ends_with(b".htm") {
        Some(Kind::Html)
    } else {
        name.ends_with(b".css").then_some(Kind::Css)
    }
}

/// What the name of a local copy says about it. The suffix comes before the
/// query, unless -E added one at the end.
fn copied(opt: &Options, name: &OsStr) -> Option<Kind> {
    let path = split(name.as_bytes(), b'?').0;
    let added = named(name).filter(|_| opt.adjust);
    added.or_else(|| named(OsStr::from_bytes(path)))
}

/// The name that the reply gives a file: that of --content-disposition, or of
/// --trust-server-names after a redirect, with the suffix that -E adds.
fn rename(
    opt: &Options,
    reply: &Response,
    url: &Url,
    name: &OsStr,
    moved: bool,
) -> Result<OsString> {
    let given = reply.disposition().filter(|_| opt.given_name);
    let mut name = match given {
        Some(name) => OsStr::from_bytes(&name).to_owned(),
        None if moved && opt.last_name => OsStr::from_bytes(&url.filename()?).to_owned(),
        None => name.to_owned(),
    };
    // A 416 describes its own body.
    let kind = page(reply).filter(|_| reply.status != 416);
    if opt.adjust && kind != named(&name) {
        match kind {
            Some(Kind::Html) => name.push(".html"),
            Some(Kind::Css) => name.push(".css"),
            _ => {}
        }
    }
    Ok(name)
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

fn exceeded(limit: usize) -> io::Error {
    io::Error::new(NotFound, format!("{limit} redirections exceeded."))
}

/// The error for a reply whose status is not a success.
fn refusal(reply: &Response, url: &Url) -> io::Error {
    let refused = Refused {
        status: reply.status,
        reason: String::from_utf8_lossy(&reply.reason).into_owned(),
        url: show(url),
    };
    io::Error::new(NotFound, refused)
}

/// The header of the reply that a URL leads to, and the URL that gave it.
fn header(
    mut url: Url,
    opt: &Options,
    auth: &mut auth::Auth,
    head: bool,
) -> Result<(Response, Url)> {
    let limit = opt.redirects.unwrap_or(20);
    let mut hops = 0;
    while hops <= limit {
        let ask = Ask {
            head,
            ..Ask::default()
        };
        let (reply, _) = exchange(&url, opt, auth, &ask)?;
        if !matches!(reply.status, 301 | 302 | 303 | 307 | 308) {
            return Ok((reply, url));
        }
        url = redirect(&url, &reply)?;
        hops += 1;
    }
    Err(exceeded(limit))
}

/// Ask for the type of a file that is complete on disk, and for the URL that
/// its links start from, which is the last one after redirects. Some servers
/// refuse HEAD or leave the type out of its reply (RFC 9110 section 9.3.2), so
/// fall back to the header of a GET and drop the connection. A GET without a
/// type means no links, as in a first download.
fn ask(url: &Url, opt: &Options, auth: &mut auth::Auth) -> Result<(Kind, Url)> {
    if let Ok((reply, last)) = header(url.clone(), opt, auth, true) {
        if let Some(kind) = page(&reply).filter(|_| (200..300).contains(&reply.status)) {
            return Ok((kind, last));
        }
    }
    let (reply, last) = header(url.clone(), opt, auth, false)?;
    if !(200..300).contains(&reply.status) {
        return Err(refusal(&reply, &last));
    }
    Ok((page(&reply).unwrap_or(Kind::Other), last))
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
    if !walk.reads(opt, depth) || kind == Some(Kind::Other) {
        return Ok(());
    }
    // -nc sent no request for `/p` kept as `p/index.html`. That name is ours,
    // and only the server knows if `/p` leads to `/p/`, where links start.
    let ours = opt.no_clobber && target.nested;
    let kind = kind.or_else(|| copied(opt, &target.name).filter(|_| !ours));
    if opt.output.is_some() {
        // With -O the page is somewhere inside the combined file.
        return if kind.is_some() || ask(url, opt, &mut walk.auth)?.0 != Kind::Other {
            Err(io::Error::other(
                "cannot read links back from a combined output file",
            ))
        } else {
            Ok(())
        };
    }
    let mut file = entry(&target.parent, &target.name).open_read_nofollow()?;
    if let Some(saved) = &target.file {
        let meta = file.metadata()?;
        let saved = saved.metadata()?;
        if (meta.dev(), meta.ino()) != (saved.dev(), saved.ino()) {
            return Err(io::Error::other("local file changed"));
        }
    } else if walk.saved(&file)? {
        // With -nd -nc this is another page of the same name.
        return Ok(());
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
    let (kind, url) = match kind {
        Some(kind) => (kind, url.clone()),
        // Do not ask about a file without links. The scan for CSS also takes
        // those in HTML comments.
        None if scan(Kind::Css)?.is_none() => return Ok(()),
        None => ask(url, opt, &mut walk.auth)?,
    };
    match scan(kind)? {
        Some(links) => follow(walk, &url, links, depth, opt),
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
    let head = opt.spider && !opt.walks();
    let mut body = opt.body()?;
    let limit = opt.redirects.unwrap_or(20);
    let mut hops = 0;
    let mut renamed = false;
    while hops <= limit {
        if job.keeps(target) {
            // Only its links count, so do not ask for the rest of it.
            target.offset = 0;
        }
        let ask = Ask {
            offset: target.offset,
            since: since.as_deref(),
            head,
            body: body.as_ref().map(|(verb, body)| (*verb, body.as_deref())),
        };
        let (reply, mut input) = exchange(&url, opt, &mut walk.auth, &ask)?;
        let partial = reply.status == 206;
        if target.offset > 0 && matches!(reply.status, 206 | 416) {
            // The bytes on disk belong to another file if this one has
            // another name, so ask again for what that one lacks.
            let name = rename(opt, &reply, &url, &target.name, hops > 0)?;
            if name != target.name && opt.output.is_none() {
                if renamed {
                    // The name keeps changing, so take the whole file.
                    target.offset = 0;
                } else {
                    target.rename(opt, original, walk, name)?;
                }
                renamed = true;
                since = target.modified.and_then(format_date);
                continue;
            }
        }
        match reply.status {
            301 | 302 | 303 | 307 | 308 => {
                // The wget manual: a POST stays a POST after a redirect,
                // except that 303 asks for a GET.
                if reply.status == 303 {
                    body = None
                }
                url = redirect(&url, &reply)?;
                if opt.walks()
                    && opt.tree()
                    && opt.output.is_none()
                    && !opt.spider
                    && url.host == original.host
                    && !original.path().ends_with(b"/")
                    && url.path().strip_suffix(b"/") == Some(original.path())
                {
                    let mut local = original.clone();
                    local.target = url.target.clone();
                    *target = Target::new(opt, &local, walk, target.unwanted)?;
                    since = target.modified.and_then(format_date);
                }
                hops += 1;
                continue;
            }
            304 if since.is_some() && target.offset == 0 => {
                job.done = Some(unchanged(&url));
                return cached(target, walk, &url, depth, opt, None);
            }
            416 if target.offset > 0
                && reply.header(b"Content-Range")
                    == Some(format!("bytes */{}", target.offset).as_bytes()) =>
            {
                job.done = Some(unchanged(&url));
                return cached(target, walk, &url, depth, opt, None);
            }
            200..=299 => {}
            _ => return Err(refusal(&reply, &url)),
        }
        if head {
            if opt.terse {
                let reason = String::from_utf8_lossy(&reply.reason);
                let (time, url) = (clock(), show(&url));
                opt.say(format_args!("{time} URL: {url} {} {reason}", reply.status));
            }
            return Ok(());
        }
        if !partial {
            let name = rename(opt, &reply, &url, &target.name, hops > 0)?;
            if name != target.name {
                target.rename(opt, original, walk, name)?;
            }
            // A redirect or an earlier try can lead to a file to keep, too.
            if job.keeps(target) {
                return keep(job, &url, target, walk, depth, Some(&reply));
            }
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
            && reply.length().is_some()
            && target.size(opt) == reply.length()
        {
            job.done = Some(unchanged(&url));
            return cached(target, walk, &url, depth, opt, page(&reply));
        }
        let css = page(&reply).filter(|k| *k != Kind::Other);
        let css = css.map(|kind| kind == Kind::Css);
        let start = if partial { target.offset } else { 0 };
        let total = reply.length().map(|n| n + start);
        let kind = page(&reply).filter(|_| walk.reads(opt, depth));
        let mut writer = target.writer(job, partial)?;
        let mut out = Limited(
            Paced::new(&mut writer, Some(opt.rate), None),
            expected.unwrap_or(u64::MAX),
            kind.filter(|_| !partial).and_then(Kind::links),
        );
        let n = if opt.decode && !partial {
            reply.copy_decoded(&mut input, &mut out)?
        } else {
            reply.copy_body(&mut input, &mut out)?
        };
        if expected.is_some_and(|len| len != n) {
            return Err(io::Error::new(InvalidData, "incomplete partial response"));
        }
        let links = out.2;
        writer.flush()?;
        drop(writer);
        job.received = job.received.saturating_add(n);
        target.timestamp(time)?;
        job.done = Some(Done {
            url: url.clone(),
            size: n + start,
            total,
            css,
        });
        if partial && kind.is_some() {
            return cached(target, walk, &url, depth, opt, kind);
        }
        if let Some(links) = links {
            follow(walk, &url, links, depth, opt)?;
        }
        return Ok(());
    }
    Err(exceeded(limit))
}
/// The end of a request that found the local copy up to date.
fn unchanged(url: &Url) -> Done {
    Done {
        url: url.clone(),
        size: 0,
        total: None,
        css: None,
    }
}
