//! Passive FTP. Ignore the advertised address and reuse the control peer.
use super::*;
use bu_http::Paced;
use spider::Walk;

struct Session<'a> {
    input: BufReader<TcpStream>,
    opt: &'a Options,
}
impl Session<'_> {
    fn receive(&mut self) -> Result<Vec<u8>> {
        if self.opt.show {
            bu_ftp::reply(&mut self.input, self.opt.messages.writer())
        } else {
            bu_ftp::reply(&mut self.input, io::sink())
        }
    }
    fn send(&mut self, verb: &[u8], arg: &[u8]) -> Result<Vec<u8>> {
        let mut line = verb.to_vec();
        if !arg.is_empty() {
            line.push(b' ');
            line.extend(arg)
        }
        if line.iter().any(|b| matches!(b, 0 | 10 | 13)) {
            return Err(io::Error::other("invalid FTP operand"));
        }
        line.extend(b"\r\n");
        self.input.get_mut().write_all(&line)?;
        self.receive()
    }
    fn ok(&mut self, verb: &[u8], arg: &[u8]) -> Result<Vec<u8>> {
        let line = self.send(verb, arg)?;
        check(&line, b'2')?;
        Ok(line)
    }
    fn data(&mut self) -> Result<TcpStream> {
        let mut addr = self.input.get_ref().peer_addr()?;
        let mut answer = self.send(b"EPSV", b"")?;
        if answer.starts_with(b"5") && addr.is_ipv4() {
            answer = self.ok(b"PASV", b"")?
        }
        addr.set_port(bu_ftp::passive_port(&answer)?);
        let (limit, read) = limits(self.opt);
        let stream = bu_inet::connect(addr, limit)?;
        stream.set_read_timeout(read)?;
        Ok(stream)
    }
}
fn check(line: &[u8], class: u8) -> Result<()> {
    if line.first() == Some(&class) {
        Ok(())
    } else if line.starts_with(b"530") || line.starts_with(b"332") {
        // RFC 959 section 4.2: not logged in, and an account is needed.
        Err(auth::denied("the FTP server refused the login"))
    } else {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "FTP command refused",
        ))
    }
}

fn mtime(line: &[u8]) -> Option<SystemTime> {
    let value = line.get(4..18)?;
    if !value.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let s = std::str::from_utf8(value).ok()?;
    parse_time(&format!(
        "{}-{}-{} {}:{}:{}",
        &s[..4],
        &s[4..6],
        &s[6..8],
        &s[8..10],
        &s[10..12],
        &s[12..]
    ))
}

const LINE: u64 = 16 * 1024;

/// The reference for a file or directory in one line of a Unix listing.
fn listed(line: &[u8]) -> Option<Vec<u8>> {
    let directory = line.starts_with(b"d");
    if !directory && !line.starts_with(b"-") {
        return None;
    }
    let mut name = line.trim_ascii_end();
    for _ in 0..8 {
        name = name
            .iter()
            .position(u8::is_ascii_whitespace)
            .map_or(&[][..], |i| name[i..].trim_ascii_start());
    }
    if matches!(name, b"" | b"." | b"..") || name.contains(&b'/') || name.len() > 8192 {
        return None;
    }
    let mut link = b"./".to_vec();
    for b in name {
        match *b {
            b'%' => link.extend(b"%25"),
            b'#' => link.extend(b"%23"),
            b'?' => link.extend(b"%3F"),
            v => link.push(v),
        }
    }
    if directory {
        link.push(b'/')
    }
    Some(link)
}

pub(super) fn get(
    job: &mut Job<'_>,
    url: &Url,
    target: &mut Target,
    walk: &mut Walk,
    depth: usize,
) -> Result<()> {
    let opt = job.opt;
    let mut session = Session {
        input: BufReader::new(connect(opt, url)?),
        opt,
    };
    check(&session.receive()?, b'2')?;
    let login = opt.login(url)?;
    let (user, password) = match &login {
        Some(login) => (login.user.clone(), &login.password[..]),
        None => {
            let name = split(url.login.as_deref().unwrap_or_default(), b':').0;
            let name = Some(url::decode(name))
                .filter(|v| !v.is_empty())
                .or_else(|| Some(opt.user.as_ref()?.as_bytes().to_vec()));
            (
                name.unwrap_or_else(|| b"anonymous".to_vec()),
                &b"guest@"[..],
            )
        }
    };
    let answer = session.send(b"USER", &user)?;
    if answer.starts_with(b"331") {
        session.ok(b"PASS", password)?;
    } else {
        check(&answer, b'2')?
    }
    session.ok(b"TYPE", b"I")?;
    if url.dir() != b"/" {
        session.ok(b"CWD", &url::decode(&url.dir()[1..url.dir().len() - 1]))?;
    }
    if url.path().ends_with(b"/") {
        if opt.spider && !opt.walks() {
            return Ok(());
        }
        let mut data = BufReader::new(session.data()?);
        check(&session.send(b"LIST", b"")?, b'1')?;
        let descend = walk.descend(opt, depth);
        let base = std::rc::Rc::new(url.clone());
        let mut received = 0;
        {
            let mut output = if opt.mirror || !opt.walks() {
                Some(target.writer(job, false)?)
            } else {
                None
            };
            let mut line = Vec::new();
            loop {
                line.clear();
                let n = data.by_ref().take(LINE).read_until(b'\n', &mut line)?;
                if n == 0 {
                    break;
                }
                if n as u64 == LINE && !line.ends_with(b"\n") {
                    return Err(io::Error::other("FTP listing line exceeds 16 KiB"));
                }
                received += n as u64;
                if let Some(output) = &mut output {
                    output.write_all(&line)?;
                }
                if let Some(link) = descend.then(|| listed(&line)).flatten() {
                    walk.enqueue(&base, &link, depth, opt)?;
                }
            }
            if let Some(output) = &mut output {
                output.flush()?;
            }
        }
        job.received = job.received.saturating_add(received);
        drop(data);
        check(&session.receive()?, b'2')?;
        return Ok(());
    }
    let name = url.filename()?;
    let size = session.send(b"SIZE", &name)?;
    let length = if size.starts_with(b"213 ") {
        std::str::from_utf8(&size[4..])
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
    } else {
        None
    };
    if opt.spider {
        check(&size, b'2')?;
        return Ok(());
    }
    let modified = session.send(b"MDTM", &name)?;
    let time = if modified.starts_with(b"213 ") {
        mtime(&modified)
    } else {
        None
    };
    if target
        .modified
        .zip(time)
        .is_some_and(|(local, remote)| local >= remote)
        && length.is_some()
        && target.size(opt) == length
    {
        return Ok(());
    }
    if target.offset > 0 && length.is_some_and(|len| len <= target.offset) {
        return Ok(());
    }
    let mut data = session.data()?;
    let append = target.offset > 0
        && session
            .send(b"REST", target.offset.to_string().as_bytes())?
            .starts_with(b"350");
    check(&session.send(b"RETR", &name)?, b'1')?;
    let mut output = target.writer(job, append)?;
    let mut paced = Paced::new(&mut output, Some(opt.rate), None);
    let n = io::copy(&mut data, &mut paced)?;
    drop(data);
    output.flush()?;
    drop(output);
    job.received = job.received.saturating_add(n);
    check(&session.receive()?, b'2')?;
    let size = n.saturating_add(if append { target.offset } else { 0 });
    if length.is_some_and(|len| len != size) {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    job.done = Some(Done {
        url: url.clone(),
        size,
        total: length,
        css: None,
    });
    target.timestamp(time)
}
