use super::*;
use bu_http::Response;
use spider::Walk;
use std::io::ErrorKind::{InvalidData, NotFound, PermissionDenied};

fn exchange(
    url: &Url,
    opt: &Options,
    offset: u64,
    since: Option<&str>,
    head: bool,
) -> Result<(Response, BufReader<Box<dyn Read>>)> {
    let tcp = connect(url)?;
    let stream: Box<dyn Read> = if url.scheme == Scheme::Https {
        if opt.insecure && !opt.quiet {
            eprintln!("wget: WARNING: server identity checking is disabled")
        }
        let mut tls = bu_tls::Client::connect(tcp, &url.host, !opt.insecure)
            .map_err(|e| io::Error::new(PermissionDenied, e))?;
        bu_http::request(&mut tls, &url.authority, &url.target, head, offset, since)?;
        Box::new(tls)
    } else {
        bu_http::request(&tcp, &url.authority, &url.target, head, offset, since)?;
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

struct Limited<W>(W, u64);
impl<W: Write> Write for Limited<W> {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        if buf.len() as u64 > self.1 {
            return Err(io::Error::new(InvalidData, "response exceeds size limit"));
        }
        self.1 -= buf.len() as u64;
        self.0.write_all(buf)?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> Result<()> {
        self.0.flush()
    }
}
fn limited(reply: Response, mut input: impl BufRead, limit: u64) -> Result<Vec<u8>> {
    let mut out = Limited(Vec::new(), limit);
    reply.copy_body(&mut input, &mut out)?;
    Ok(out.0)
}

fn robots(base: &Url, opt: &Options) -> Result<Vec<u8>> {
    let (reply, input) = exchange(&base.resolve(b"/robots.txt")?, opt, 0, None, false)?;
    match reply.status {
        200 => limited(reply, input, 512 * 1024),
        400..=499 => Ok(Vec::new()),
        _ => Err(io::Error::other("unable to retrieve robots.txt")),
    }
}

// A 304 applies only to the document. Its links still need timestamp checks.
fn cached(target: &Target, walk: &mut Walk, url: &Url, depth: usize, opt: &Options) -> Result<()> {
    let name = target.name.as_bytes().to_ascii_lowercase();
    if !walk.descend(opt, depth)
        || !(name.ends_with(b".html") || name.ends_with(b".htm") || name.ends_with(b".css"))
    {
        return Ok(());
    }
    let file = entry(&target.parent, &target.name).open_read_nofollow()?;
    let meta = file.metadata()?;
    let saved = target
        .file
        .as_ref()
        .ok_or_else(|| io::Error::other("missing local file"))?
        .metadata()?;
    if (meta.dev(), meta.ino()) != (saved.dev(), saved.ino()) {
        return Err(io::Error::other("local file changed"));
    }
    let mut page = Vec::new();
    file.take(4 * 1024 * 1024 + 1).read_to_end(&mut page)?;
    if page.len() > 4 * 1024 * 1024 {
        return Err(io::Error::other("recursive document too large"));
    }
    if walk.robots.is_none() {
        walk.robots = Some(robots(url, opt)?)
    }
    walk.scan(url, &page, depth, opt)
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
    let since = target.modified.and_then(format_date);
    let head = opt.spider && !opt.recursive;
    for _ in 0..=20 {
        let (reply, mut input) = exchange(&url, opt, target.offset, since.as_deref(), head)?;
        let partial = reply.status == 206;
        match reply.status {
            301 | 302 | 303 | 307 | 308 => {
                let next = url.resolve(
                    reply
                        .header(b"location")
                        .ok_or_else(|| io::Error::new(InvalidData, "missing Location"))?,
                )?;
                if next.scheme == Scheme::Ftp
                    || url.scheme == Scheme::Https && next.scheme != Scheme::Https
                {
                    return Err(io::Error::new(InvalidData, "unsafe redirect"));
                }
                url = next;
                continue;
            }
            304 if since.is_some() && target.offset == 0 => {
                return cached(target, walk, &url, depth, opt)
            }
            416 if target.offset > 0
                && reply.header(b"Content-Range")
                    == Some(format!("bytes */{}", target.offset).as_bytes()) =>
            {
                return Ok(())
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
            return cached(target, walk, &url, depth, opt);
        }
        let kind = split(reply.header(b"Content-Type").unwrap_or_default(), b';')
            .0
            .trim_ascii()
            .to_ascii_lowercase();
        let scan = walk.descend(opt, depth)
            && matches!(
                kind.as_slice(),
                b"text/html" | b"application/xhtml+xml" | b"text/css"
            );
        let mut writer = target.writer(job, partial)?;
        let mut page = None;
        if scan && !partial {
            let bytes = limited(reply, input, 4 * 1024 * 1024)?;
            writer.write_all(&bytes)?;
            page = Some(bytes);
        } else {
            let n = reply.copy_body(
                &mut input,
                Limited(&mut writer, expected.unwrap_or(u64::MAX)),
            )?;
            if expected.is_some_and(|len| len != n) {
                return Err(io::Error::new(InvalidData, "incomplete partial response"));
            }
        }
        writer.flush()?;
        drop(writer);
        target.timestamp(time)?;
        if partial && scan {
            return cached(target, walk, &url, depth, opt);
        }
        if let Some(bytes) = page {
            if walk.robots.is_none() {
                walk.robots = Some(robots(&url, opt)?)
            }
            walk.scan(&url, &bytes, depth, opt)?;
        }
        return Ok(());
    }
    Err(io::Error::new(InvalidData, "too many redirects"))
}
