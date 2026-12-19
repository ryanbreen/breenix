//! The file service runs only after the worker has taken the account's identity.
//! RFC 959 section 4, RFC 2428, and RFC 3659.
use std::{
    env,
    ffi::OsStr,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    net::{IpAddr, SocketAddr, TcpListener, TcpStream},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    time::Duration,
};

const BLOCK: Duration = Duration::from_secs(60);
const FEAT: &[u8] = b"211-Features\r\n EPRT\r\n EPSV\r\n MDTM\r\n MLST Type*;Size*;Modify*;\r\n REST STREAM\r\n SIZE\r\n211 End\r\n";

/// Close on overflow so the parser cannot interpret a suffix as another command.
pub(super) fn line(input: &mut BufReader<TcpStream>, bytes: &mut Vec<u8>) -> io::Result<bool> {
    bytes.clear();
    if input.take(4097).read_until(b'\n', bytes)? == 0 {
        return Ok(false);
    }
    if bytes.len() > 4096 || bytes.pop() != Some(b'\n') {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    if bytes.contains(&0) || bytes.contains(&b'\r') {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(true)
}
pub(super) fn split(bytes: &[u8]) -> (Vec<u8>, &[u8]) {
    let mut words = bytes.splitn(2, |&b| b == b' ');
    (
        words.next().unwrap_or_default().to_ascii_uppercase(),
        words.next().unwrap_or_default(),
    )
}
pub(super) fn common(verb: &[u8], arg: &[u8], binary: &mut bool) -> Option<&'static [u8]> {
    Some(match verb {
            b"TYPE" if arg.eq_ignore_ascii_case(b"I") || arg.eq_ignore_ascii_case(b"L 8") => {
                *binary = true;
                b"200 Binary\r\n"
            }
            b"TYPE" if arg.eq_ignore_ascii_case(b"A") || arg.eq_ignore_ascii_case(b"A N") => {
                *binary = false;
                b"200 ASCII\r\n"
            }
        b"TYPE" => b"504 Unsupported parameter\r\n",
        b"FEAT"=>FEAT,
        b"SYST"=>b"215 UNIX Type: L8\r\n",
        b"NOOP"=>b"200 OK\r\n",
        b"HELP"=>b"214 STAT USER PASS TYPE PORT EPRT PASV EPSV LIST NLST MLST MLSD RETR STOR APPE REST SIZE MDTM CWD PWD MKD RMD RNFR RNTO DELE QUIT\r\n",
        _=>return None,
    })
}

enum Channel {
    Active(SocketAddr),
    Passive(TcpListener),
}

fn decimal<T: std::str::FromStr>(s: &[u8]) -> Option<T> {
    if !s.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(s).ok()?.parse().ok()
}
/// Restrict active transfers to unprivileged ports on the control peer.
fn active(remote: IpAddr, extended: bool, arg: &[u8]) -> Option<SocketAddr> {
    let addr = if extended {
        let d = *arg.first()?;
        if !d.is_ascii_graphic() {
            return None;
        }
        let mut f = arg[1..].split(|&b| b == d);
        let family = f.next()?;
        let ip = bu_inet::parse_ip(f.next()?)?;
        let port = decimal(f.next()?)?;
        if !matches!((family, ip), (b"1", IpAddr::V4(_)) | (b"2", IpAddr::V6(_)))
            || !f.next()?.is_empty()
            || f.next().is_some()
        {
            return None;
        }
        SocketAddr::new(ip, port)
    } else {
        let mut f = arg.split(|&b| b == b',');
        let mut n = [0u8; 6];
        for x in &mut n {
            *x = decimal(f.next()?)?;
        }
        if f.next().is_some() {
            return None;
        }
        bu_inet::socket_from_octets(&n[..4], [n[4], n[5]])?
    };
    (addr.ip() == remote && addr.port() >= 1024).then_some(addr)
}
impl Channel {
    fn open(self, peer: IpAddr) -> io::Result<TcpStream> {
        match self {
            Self::Active(addr) => bu_inet::connect(addr, Some(BLOCK)),
            Self::Passive(listener) => {
                if !bu_inet::ready(&listener, false, Some(BLOCK))?.0 {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                let (data, source) = listener.accept()?;
                if source.ip() != peer {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                data.set_read_timeout(Some(BLOCK))?;
                data.set_write_timeout(Some(BLOCK))?;
                Ok(data)
            }
        }
    }
}

fn timestamp(meta: &Metadata, fmt: &str) -> io::Result<String> {
    bu_time::Timestamp::new(meta.mtime(), 0)
        .and_then(|t| bu_time::Zone::utc().format(t, fmt))
        .map_err(|_| io::ErrorKind::InvalidData.into())
}
fn facts(meta: &Metadata, name: &[u8], out: &mut impl Write) -> io::Result<()> {
    if meta.is_dir() {
        out.write_all(b"Type=dir;")?;
    } else {
        write!(out, "Type=file;Size={};", meta.len())?
    }
    write!(out, "Modify={}; ", timestamp(meta, "%Y%m%d%H%M%S")?)?;
    out.write_all(name)?;
    out.write_all(b"\r\n")
}
fn list(path: &Path, verb: &[u8], mut out: TcpStream) -> io::Result<()> {
    let mut path = path;
    if verb == b"LIST" {
        let bytes = path.as_os_str().as_bytes();
        let mut args = bytes.splitn(2, |&b| b == b' ');
        if matches!(args.next(), Some(b"-l" | b"-a" | b"-la" | b"-al")) {
            path = Path::new(OsStr::from_bytes(args.next().unwrap_or(b".")));
        }
    }
    let mut show = |entry: &Path, name: &[u8]| {
        // A path containing a line delimiter cannot be sent on its own line.
        if name.iter().any(|&b| matches!(b, 10 | 13)) {
            return Ok(());
        }
        if verb == b"MLSD" {
            return facts(&fs::metadata(entry)?, name, &mut out);
        }
        if verb == b"LIST" {
            let m = fs::symlink_metadata(entry)?;
            write!(
                out,
                "{} {} {} {} {} {} ",
                bu_sys::mode_string(m.mode()),
                m.nlink(),
                m.uid(),
                m.gid(),
                m.len(),
                timestamp(&m, "%b %e %H:%M")?
            )?;
        }
        out.write_all(name)?;
        out.write_all(b"\r\n")
    };
    if path.is_dir() {
        for item in fs::read_dir(path)? {
            let item = item?;
            show(&item.path(), item.file_name().as_bytes())?;
        }
        Ok(())
    } else if let Some(pattern) = path
        .file_name()
        .filter(|p| verb != b"MLSD" && p.as_bytes().iter().any(|b| b"*?[".contains(b)))
    {
        let parent = path.parent().unwrap();
        let dir = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        let mut found = false;
        for item in fs::read_dir(dir)? {
            let item = item?;
            let name = item.file_name();
            if name.as_bytes().starts_with(b".") && !pattern.as_bytes().starts_with(b".") {
                continue;
            }
            if bu_walk::matches(pattern, &name) {
                let entry = parent.join(name);
                show(&entry, entry.as_os_str().as_bytes())?;
                found = true;
            }
        }
        if !found {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(())
    } else if verb != b"MLSD" && path.exists() {
        show(path, path.as_os_str().as_bytes())
    } else {
        Err(io::ErrorKind::NotFound.into())
    }
}
fn transfer(
    verb: &[u8],
    path: &Path,
    binary: bool,
    restart: Option<u64>,
    download: Option<File>,
    mut data: TcpStream,
) -> io::Result<()> {
    if matches!(verb, b"LIST" | b"NLST" | b"MLSD") {
        return list(path, verb, data);
    }
    if download.is_none() && path.exists() && !path.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut file = match verb {
        b"RETR" => download.unwrap(),
        b"STOR" => OpenOptions::new()
            .write(true)
            .create(restart.is_none())
            .truncate(restart.is_none())
            .open(path)?,
        b"APPE" => OpenOptions::new().append(true).create(true).open(path)?,
        _ => unreachable!(),
    };
    if let Some(position) = restart {
        if position > file.metadata()?.len() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        file.seek(SeekFrom::Start(position))?;
    }
    match (verb == b"RETR", binary) {
        (true, true) => io::copy(&mut file, &mut data)?,
        (true, false) => bu_ftp::ascii(file, data, true)?,
        (false, true) => io::copy(&mut data, &mut file)?,
        (false, false) => bu_ftp::ascii(data, file, false)?,
    };
    Ok(())
}

fn quoted(name: &[u8]) -> io::Result<Vec<u8>> {
    let mut result = b"257 \"".to_vec();
    for &b in name {
        if matches!(b, 10 | 13) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if b == b'"' {
            result.push(b)
        }
        result.push(b)
    }
    result.extend(b"\"\r\n");
    Ok(result)
}

fn metadata(verb: &[u8], path: &Path, binary: bool) -> io::Result<Vec<u8>> {
    let m = fs::metadata(path)?;
    if verb == b"MLST" {
        let mut out = b"250-Listing\r\n ".to_vec();
        facts(&m, path.as_os_str().as_bytes(), &mut out)?;
        out.extend(b"250 End\r\n");
        return Ok(out);
    }
    if !m.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let value = if verb == b"MDTM" {
        timestamp(&m, "%Y%m%d%H%M%S")?
    } else if binary {
        m.len().to_string()
    } else {
        bu_ftp::ascii(File::open(path)?, io::sink(), true)?.to_string()
    };
    Ok(format!("213 {value}\r\n").into_bytes())
}
fn path(arg: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(arg))
}

#[derive(Default)]
struct State {
    binary: bool,
    epsv_only: bool,
    channel: Option<Channel>,
    restart: Option<u64>,
    rename: Option<PathBuf>,
}
impl State {
    fn passive(&mut self, local: IpAddr, extended: bool, arg: &[u8]) -> io::Result<Vec<u8>> {
        self.channel = None;
        if extended && arg.eq_ignore_ascii_case(b"ALL") {
            self.epsv_only = true;
            return Ok(b"200 EPSV only\r\n".to_vec());
        }
        if (!extended && local.is_ipv6())
            || (!arg.is_empty() && arg != if local.is_ipv4() { b"1" } else { b"2" })
        {
            return Ok(b"522 Unsupported address family\r\n".to_vec());
        }
        let listener = TcpListener::bind((local, 0))?;
        let port = listener.local_addr()?.port();
        self.channel = Some(Channel::Passive(listener));
        let reply = if extended {
            format!("229 Entering Extended Passive Mode (|||{port}|)\r\n")
        } else {
            format!(
                "227 Entering Passive Mode ({},{},{})\r\n",
                local.to_string().replace('.', ","),
                port >> 8,
                port & 255
            )
        };
        Ok(reply.into_bytes())
    }

    fn command(&mut self, mut control: &TcpStream, verb: &[u8], arg: &[u8]) -> io::Result<Vec<u8>> {
        let restart = self.restart.take();
        let rename = self.rename.take();
        if let Some(answer) = common(verb, arg, &mut self.binary) {
            return Ok(answer.to_vec());
        }
        let file = path(arg);
        let target = if arg.is_empty() { Path::new(".") } else { file };
        let reply: &[u8] = match verb {
            b"USER" | b"PASS" => b"503 Already logged in\r\n",
            b"MODE" if arg.eq_ignore_ascii_case(b"S") => b"200 Stream\r\n",
            b"STRU" if arg.eq_ignore_ascii_case(b"F") => b"200 File\r\n",
            b"MODE" | b"STRU" => b"504 Unsupported parameter\r\n",
            b"ALLO" | b"ACCT" => b"202 Not needed\r\n",
            b"ABOR" => {
                self.channel = None;
                b"225 No transfer in progress\r\n"
            }
            b"PWD" | b"XPWD" => return quoted(env::current_dir()?.as_os_str().as_bytes()),
            b"CWD" | b"XCWD" => {
                env::set_current_dir(file)?;
                b"250 Changed directory\r\n"
            }
            b"CDUP" | b"XCUP" => {
                env::set_current_dir("..")?;
                b"250 Changed directory\r\n"
            }
            b"MKD" | b"XMKD" => {
                fs::create_dir(file)?;
                return quoted(arg);
            }
            b"RMD" | b"XRMD" => {
                fs::remove_dir(file)?;
                b"250 Removed directory\r\n"
            }
            b"DELE" => {
                fs::remove_file(file)?;
                b"250 Deleted\r\n"
            }
            b"RNFR" => {
                fs::symlink_metadata(file)?;
                self.rename = Some(file.into());
                b"350 Ready for name\r\n"
            }
            b"RNTO" => {
                let Some(from) = rename else {
                    return Ok(b"503 RNFR required\r\n".to_vec());
                };
                fs::rename(from, file)?;
                b"250 Renamed\r\n"
            }
            b"STAT" if arg.is_empty() => {
                if self.binary {
                    b"211 Logged in, TYPE I, MODE S, STRU F\r\n"
                } else {
                    b"211 Logged in, TYPE A, MODE S, STRU F\r\n"
                }
            }
            b"STAT" => {
                let meta = fs::metadata(file)?;
                let code = if meta.is_dir() { 212 } else { 213 };
                let mut out = format!("{code}-Status\r\n ").into_bytes();
                facts(&meta, arg, &mut out)?;
                write!(out, "{code} End\r\n")?;
                return Ok(out);
            }
            b"SIZE" | b"MDTM" => return metadata(verb, file, self.binary),
            b"MLST" => return metadata(verb, target, self.binary),
            b"REST" if self.binary => {
                self.restart = decimal(arg);
                if self.restart.is_some() {
                    b"350 Restart accepted\r\n"
                } else {
                    b"501 Invalid offset\r\n"
                }
            }
            b"REST" => b"504 Select binary first\r\n",
            b"PORT" | b"EPRT" | b"PASV" if self.epsv_only => b"501 EPSV ALL active\r\n",
            b"PORT" | b"EPRT" => {
                self.channel =
                    active(control.peer_addr()?.ip(), verb == b"EPRT", arg).map(Channel::Active);
                if self.channel.is_some() {
                    b"200 Data address accepted\r\n"
                } else {
                    b"501 Invalid data address\r\n"
                }
            }
            b"PASV" | b"EPSV" => {
                return self.passive(control.local_addr()?.ip(), verb == b"EPSV", arg)
            }
            b"RETR" | b"STOR" | b"APPE" | b"LIST" | b"NLST" | b"MLSD" => {
                let Some(ch) = self.channel.take() else {
                    return Ok(b"425 Select a data connection first\r\n".to_vec());
                };
                let download = if verb == b"RETR" {
                    if !file.is_file() {
                        return Err(io::ErrorKind::InvalidInput.into());
                    }
                    let mut source = File::open(file)?;
                    let meta = source.metadata()?;
                    if !meta.is_file() || restart.is_some_and(|n| n > meta.len()) {
                        return Err(io::ErrorKind::InvalidInput.into());
                    }
                    if let Some(offset) = restart {
                        source.seek(SeekFrom::Start(offset))?;
                    }
                    Some(source)
                } else {
                    None
                };
                control.write_all(b"150 Opening data connection\r\n")?;
                let Ok(data) = ch.open(control.peer_addr()?.ip()) else {
                    return Ok(b"425 Data connection failed\r\n".to_vec());
                };
                let src = if matches!(verb, b"LIST" | b"NLST" | b"MLSD") {
                    target
                } else {
                    file
                };
                let position = if verb == b"STOR" { restart } else { None };
                if transfer(verb, src, self.binary, position, download, data).is_ok() {
                    b"226 Transfer complete\r\n"
                } else {
                    b"550 Transfer failed\r\n"
                }
            }
            _ => b"502 Command unavailable\r\n",
        };
        Ok(reply.to_vec())
    }
}

pub(super) fn serve(
    mut input: BufReader<TcpStream>,
    log_files: bool,
    binary: bool,
) -> io::Result<()> {
    let mut state = State {
        binary,
        ..State::default()
    };
    let mut bytes = Vec::new();
    while line(&mut input, &mut bytes)? {
        let (verb, arg) = split(&bytes);
        let mut control = input.get_ref();
        if verb == b"QUIT" {
            return control.write_all(b"221 Goodbye\r\n");
        }
        if log_files
            && matches!(
                verb.as_slice(),
                b"RETR" | b"STOR" | b"APPE" | b"DELE" | b"MKD" | b"RMD" | b"RNFR" | b"RNTO"
            )
        {
            let _ = bu_syslog::local(94, b"ftpd", &[verb.as_slice(), b" ", arg].concat());
        }
        let reply = state
            .command(control, &verb, arg)
            .unwrap_or_else(|_| b"550 File unavailable\r\n".to_vec());
        control.write_all(&reply)?;
    }
    Ok(())
}
