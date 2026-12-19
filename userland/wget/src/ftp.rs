//! Passive FTP. Ignore the advertised address and reuse the control peer.
use super::*;
use spider::Walk;

struct Session {
    input: BufReader<TcpStream>,
    show: bool,
}
impl Session {
    fn receive(&mut self) -> Result<Vec<u8>> {
        if self.show {
            bu_ftp::reply(&mut self.input, io::stderr().lock())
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
        bu_inet::connect(addr, Some(Duration::from_secs(60)))
    }
}
fn check(line: &[u8], class: u8) -> Result<()> {
    if line.first() == Some(&class) {
        Ok(())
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

pub(super) fn get(
    job: &mut Job<'_>,
    url: &Url,
    target: &mut Target,
    walk: &mut Walk,
    depth: usize,
) -> Result<()> {
    let opt = job.opt;
    let mut session = Session {
        input: BufReader::new(connect(url)?),
        show: opt.show,
    };
    check(&session.receive()?, b'2')?;
    let (user, password) = split(url.login.as_deref().unwrap_or(b"anonymous:guest@"), b':');
    let answer = session.send(b"USER", &url::decode(user))?;
    if answer.starts_with(b"331") {
        session.ok(b"PASS", &url::decode(password))?;
    } else {
        check(&answer, b'2')?
    }
    session.ok(b"TYPE", b"I")?;
    if url.dir() != b"/" {
        session.ok(b"CWD", &url::decode(&url.dir()[1..url.dir().len() - 1]))?;
    }
    if url.path().ends_with(b"/") {
        if opt.spider && !opt.recursive {
            return Ok(());
        }
        let mut data = session.data()?;
        check(&session.send(b"LIST", b"")?, b'1')?;
        let mut listing = Vec::new();
        Read::by_ref(&mut data)
            .take(1048577)
            .read_to_end(&mut listing)?;
        if listing.len() > 1048576 {
            return Err(io::Error::other("FTP listing exceeds 1 MiB"));
        }
        drop(data);
        check(&session.receive()?, b'2')?;
        if opt.mirror || !opt.recursive {
            target.writer(job, false)?.write_all(&listing)?;
        }
        if walk.descend(opt, depth) {
            for line in listing.split(|b| *b == 10) {
                let directory = line.starts_with(b"d");
                if !directory && !line.starts_with(b"-") {
                    continue;
                }
                let mut name = line.trim_ascii_end();
                for _ in 0..8 {
                    name = name
                        .iter()
                        .position(u8::is_ascii_whitespace)
                        .map_or(&[][..], |i| name[i..].trim_ascii_start());
                }
                if matches!(name, b"" | b"." | b"..") || name.contains(&b'/') || name.len() > 8192 {
                    continue;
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
                walk.enqueue(url.resolve(&link)?, depth, opt)?;
            }
        }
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
        && target
            .file
            .as_ref()
            .is_some_and(|f| f.metadata().is_ok_and(|m| Some(m.len()) == length))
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
    let n = io::copy(&mut data, &mut output)?;
    drop(data);
    output.flush()?;
    drop(output);
    check(&session.receive()?, b'2')?;
    if length.is_some_and(|len| len != n.saturating_add(if append { target.offset } else { 0 })) {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    target.timestamp(time)
}
