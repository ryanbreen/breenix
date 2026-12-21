//! Address types and address options from socat(1).
use super::*;
use std::{
    net::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{
            fs::{symlink, MetadataExt, OpenOptionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::PathBuf,
};

// Only remove the entry that we created. In particular, never unlink a
// pre-existing UNIX socket or a pre-existing link to a terminal.
pub(super) struct Cleanup(PathBuf, u64, u64);
impl Cleanup {
    pub(super) fn new(path: &Path) -> io::Result<Self> {
        let m = path.symlink_metadata()?;
        Ok(Self(path.to_owned(), m.dev(), m.ino()))
    }
}
impl Drop for Cleanup {
    fn drop(&mut self) {
        if self
            .0
            .symlink_metadata()
            .is_ok_and(|m| (m.dev(), m.ino()) == (self.1, self.2))
        {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

#[derive(Default)]
struct Options<'a> {
    bind: Option<&'a [u8]>,
    link: Option<&'a Path>,
    raw: bool,
    echo: Option<bool>,
    append: bool,
    create: bool,
    truncate: bool,
    mode: Option<u32>,
    readbytes: Option<usize>,
    nodelay: bool,
    timeout: Option<Duration>,
    reuse: bool,
    keep: bool,
}

fn parse<'a>(args: impl Iterator<Item = &'a [u8]>) -> io::Result<Options<'a>> {
    let mut o = Options::default();
    for field in args {
        let mut pair = field.splitn(2, |b| *b == b'=');
        let key = pair.next().unwrap_or_default().to_ascii_lowercase();
        match (key.as_slice(), pair.next()) {
            (b"raw" | b"rawer" | b"cfmakeraw", None) => o.raw = true,
            (b"echo", Some(b"0" | b"false")) => o.echo = Some(false),
            (b"echo", None | Some(b"1" | b"true")) => o.echo = Some(true),
            (b"link", Some(v)) => o.link = Some(path(v)),
            (b"bind", Some(v)) => o.bind = Some(v),
            (b"readbytes", Some(v)) => o.readbytes = Some(number(v)?).filter(|&n| n != 0),
            (b"connect-timeout", Some(v)) => o.timeout = Some(seconds(v)?),
            (b"nodelay", None) => o.nodelay = true,
            (b"reuseaddr", None) => o.reuse = true,
            (b"unlink-close", Some(b"0" | b"false")) => o.keep = true,
            (b"creat" | b"create", None) => o.create = true,
            (b"append", None) => o.append = true,
            (b"trunc", None) => o.truncate = true,
            (b"mode", Some(v)) => {
                o.mode = Some(u32::from_str_radix(text(v)?, 8).map_err(io::Error::other)?)
            }
            _ => return Err(io::Error::other("unsupported address option")),
        }
    }
    Ok(o)
}

pub(super) fn output(
    name: &Path,
    create: bool,
    truncate: bool,
    append: bool,
    mode: Option<u32>,
) -> io::Result<File> {
    // Check the type before opening for write, and truncate only after
    // checking the resulting descriptor. Never follow a dangling symlink.
    match name.metadata() {
        Ok(m) if m.is_file() => {
            let f = if append {
                File::options().read(true).append(true).open(name)?
            } else {
                bu_probe::image(name, true)?
            };
            if !f.metadata()?.is_file() {
                return Err(io::Error::other("expected a regular file"));
            }
            if truncate {
                f.set_len(0)?
            }
            Ok(f)
        }
        Ok(_) => Err(io::Error::other("expected a regular file")),
        Err(e) if create && e.kind() == io::ErrorKind::NotFound => File::options()
            .read(true)
            .write(true)
            .append(append)
            .create_new(true)
            .mode(mode.unwrap_or(0o666))
            .open(name),
        Err(e) => Err(e),
    }
}

pub(super) struct Endpoint {
    pub input: File,
    pub output: File,
    pub remaining: Option<usize>,
    // Keep the slave open so the master doesn't get EIO before the
    // consumer opens the link.
    _slave: Option<File>,
    _cleanup: Option<Cleanup>,
    stream: Option<Stream>,
}
enum Stream {
    Tcp(TcpStream),
    Unix(UnixStream),
}
impl Stream {
    fn fd(&self) -> io::Result<OwnedFd> {
        match self {
            Self::Tcp(s) => s.as_fd().try_clone_to_owned(),
            Self::Unix(s) => s.as_fd().try_clone_to_owned(),
        }
    }
}
impl Endpoint {
    pub fn shutdown(&self) -> io::Result<()> {
        match &self.stream {
            Some(Stream::Tcp(s)) => s.shutdown(Shutdown::Write),
            Some(Stream::Unix(s)) => s.shutdown(Shutdown::Write),
            None => Ok(()),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Family {
    V4,
    V6,
    Any,
}
impl Family {
    fn addresses(self, host: &[u8], port: u16) -> io::Result<Vec<SocketAddr>> {
        let mut addresses = bu_inet::endpoints(host, port)?;
        addresses.retain(|a| self == Self::Any || a.is_ipv4() == (self == Self::V4));
        Ok(addresses)
    }
    fn local(self, host: Option<&[u8]>, port: u16) -> io::Result<Vec<SocketAddr>> {
        if let Some(h) = host {
            return self.addresses(h, port);
        }
        Ok(vec![SocketAddr::new(
            if self == Self::V6 {
                Ipv6Addr::UNSPECIFIED.into()
            } else {
                Ipv4Addr::UNSPECIFIED.into()
            },
            port,
        )])
    }
}

pub(super) fn open(
    arg: &[u8],
    family: Family,
    reading: bool,
    writing: bool,
    notice: &mut dyn Write,
) -> io::Result<Endpoint> {
    let mut fields = arg.split(|b| *b == b',');
    let base = fields.next().unwrap_or_default();
    let mut parts = base.splitn(2, |b| *b == b':');
    let kind = parts.next().unwrap_or_default().to_ascii_uppercase();
    let value = parts.next();
    let name = kind.as_slice();
    let o = parse(fields)?;
    let family = if name.starts_with(b"TCP4") || name.starts_with(b"UDP4") {
        Family::V4
    } else if name.starts_with(b"TCP6") || name.starts_with(b"UDP6") {
        Family::V6
    } else {
        family
    };
    let mut slave = None;
    let mut cleanup = None;
    let mut stream = None;
    let mut out = None;
    let mut socket = |s: Stream| -> io::Result<File> {
        let file = File::from(s.fd()?);
        stream = Some(s);
        Ok(file)
    };
    if (o.create || o.truncate || o.append || o.mode.is_some())
        && !matches!(name, b"OPEN" | b"FILE" | b"CREATE" | b"CREAT")
        || (o.link.is_some() || o.echo.is_some() || o.raw) && name != b"PTY"
        || (o.bind.is_some() || o.reuse) && !(name.ends_with(b"-LISTEN") || name.ends_with(b"-L"))
        || (o.timeout.is_some() || o.nodelay) && !name.starts_with(b"TCP")
    {
        return Err(io::Error::other("inapplicable address option"));
    }
    let input = match (name, value) {
        (b"-" | b"STDIO", None) => {
            let stdin = io::stdin();
            let stdout = io::stdout();
            if writing {
                out = Some(File::from(stdout.as_fd().try_clone_to_owned()?));
            }
            File::from(
                if reading {
                    stdin.as_fd()
                } else {
                    stdout.as_fd()
                }
                .try_clone_to_owned()?,
            )
        }
        (b"STDIN", None) if !writing => File::from(io::stdin().as_fd().try_clone_to_owned()?),
        (b"STDOUT", None) if !reading => File::from(io::stdout().as_fd().try_clone_to_owned()?),
        (b"STDERR", None) if !reading => File::from(io::stderr().as_fd().try_clone_to_owned()?),
        (b"OPEN" | b"FILE" | b"CREAT" | b"CREATE", Some(v)) => {
            let create = matches!(name, b"CREATE" | b"CREAT");
            if writing {
                output(
                    path(v),
                    create || o.create,
                    create || o.truncate,
                    o.append,
                    o.mode,
                )?
            } else if create || o.create || o.truncate || o.append {
                return Err(io::Error::other("write option on input"));
            } else {
                File::open(path(v))?
            }
        }
        (
            b"TCP" | b"TCP4" | b"TCP6" | b"TCP-CONNECT" | b"TCP4-CONNECT" | b"TCP6-CONNECT"
            | b"UDP" | b"UDP4" | b"UDP6" | b"UDP-CONNECT" | b"UDP4-CONNECT" | b"UDP6-CONNECT"
            | b"UDP-SENDTO" | b"UDP4-SENDTO",
            Some(v),
        ) => {
            let mut pieces = v.rsplitn(2, |b| *b == b':');
            let port = pieces.next().ok_or_else(usage)?;
            let host = pieces.next().ok_or_else(usage)?;
            let tcp = name.starts_with(b"TCP");
            let addresses = family.addresses(
                host.strip_prefix(b"[")
                    .and_then(|h| h.strip_suffix(b"]"))
                    .unwrap_or(host),
                bu_inet::service(port, if tcp { b"tcp" } else { b"udp" })?,
            )?;
            if tcp {
                let s = bu_inet::try_addresses(&addresses, |a| match o.timeout {
                    Some(t) => TcpStream::connect_timeout(&a, t),
                    None => TcpStream::connect(a),
                })?;
                if o.nodelay {
                    s.set_nodelay(true)?
                }
                socket(Stream::Tcp(s))?
            } else {
                let s = bu_inet::try_addresses(&addresses, |a| {
                    let s = bu_inet::udp(a, None)?;
                    s.connect(a)?;
                    Ok(s)
                })?;
                File::from(OwnedFd::from(s))
            }
        }
        (
            b"TCP-LISTEN" | b"TCP4-LISTEN" | b"TCP6-LISTEN" | b"TCP-L" | b"TCP4-L" | b"TCP6-L",
            Some(v),
        ) => {
            let addrs = family.local(o.bind, bu_inet::service(v, b"tcp")?)?;
            let listener = TcpListener::bind(&addrs[..])?;
            writeln!(notice, "listening on {}", listener.local_addr()?)?;
            let s = listener.accept()?.0;
            if o.nodelay {
                s.set_nodelay(true)?
            }
            socket(Stream::Tcp(s))?
        }
        (
            b"UDP-LISTEN" | b"UDP4-LISTEN" | b"UDP6-LISTEN" | b"UDP-L" | b"UDP4-L" | b"UDP6-L"
            | b"UDP-RECV" | b"UDP4-RECV",
            Some(v),
        ) => {
            let addrs = family.local(o.bind, bu_inet::service(v, b"udp")?)?;
            let s = UdpSocket::bind(&addrs[..])?;
            if !name.ends_with(b"-RECV") {
                let (_, peer) = s.peek_from(&mut [0])?;
                s.connect(peer)?;
            }
            File::from(OwnedFd::from(s))
        }
        (b"UNIX" | b"UNIX-CONNECT", Some(v)) => {
            socket(Stream::Unix(UnixStream::connect(path(v))?))?
        }
        (b"UNIX-LISTEN" | b"UNIX-L", Some(v)) => {
            let l = UnixListener::bind(path(v))?;
            if !o.keep {
                cleanup = Some(Cleanup::new(path(v))?)
            }
            socket(Stream::Unix(l.accept()?.0))?
        }
        (b"PTY", None) => {
            let (master, other) = bu_sys::process::terminal_pair()?;
            if o.raw || o.echo.is_some() {
                let mut attrs = bu_sys::terminal_attributes(other.as_fd())?;
                if o.raw {
                    bu_sys::screen::raw(&mut attrs)?
                }
                if let Some(echo) = o.echo {
                    if echo {
                        attrs.c_lflag |= bu_sys::terminal::lflag::ECHO
                    } else {
                        attrs.c_lflag &= !bu_sys::terminal::lflag::ECHO
                    }
                }
                bu_sys::set_terminal_attributes(other.as_fd(), bu_sys::terminal::TCSANOW, &attrs)?;
            }
            let line = bu_sys::identity::session::terminal_name(other.as_raw_fd())
                .ok_or_else(|| io::Error::other("no terminal name"))?;
            let dev = Path::new("/dev").join(line);
            notice.write_all(b"PTY is ")?;
            notice.write_all(dev.as_os_str().as_bytes())?;
            writeln!(notice)?;
            if let Some(link) = o.link {
                symlink(dev, link)?;
                if !o.keep {
                    cleanup = Some(Cleanup::new(link)?)
                }
            }
            slave = Some(other);
            master
        }
        _ => return Err(io::Error::other("unsupported address or direction")),
    };
    let output = match out {
        Some(f) => f,
        None => input.try_clone()?,
    };
    Ok(Endpoint {
        input,
        output,
        remaining: o.readbytes,
        _slave: slave,
        _cleanup: cleanup,
        stream,
    })
}
