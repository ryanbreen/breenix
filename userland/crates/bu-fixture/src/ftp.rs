//! FTP from RFC 959, with EPSV and EPRT from RFC 2428 and SIZE and MDTM
//! from RFC 3659. Any user and password log in. The tree is read-only;
//! uploads stay in memory, visible to later sessions, for the server's
//! lifetime. Passive data uses the control port plus one; active data goes
//! only to the control connection's own address.
use crate::fixture::Tree;
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::Mutex,
};

pub(crate) struct Shared {
    tree: Mutex<Tree>,
    data: TcpListener,
}
impl Shared {
    pub(crate) fn new(tree: Tree, data: TcpListener) -> Self {
        Self {
            tree: Mutex::new(tree),
            data,
        }
    }
}

/// Resolve PATH against CWD, inside the root: `..` stops at the top.
pub(crate) fn resolve(cwd: &str, path: &str) -> String {
    let mut parts: Vec<&str> = if path.starts_with('/') {
        Vec::new()
    } else {
        cwd.split('/').filter(|p| !p.is_empty()).collect()
    };
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    parts.join("/")
}

/// `*` and `?` in one name, for NLST patterns (mget, mdelete).
pub(crate) fn glob(pattern: &[u8], name: &[u8]) -> bool {
    match (pattern.first(), name.first()) {
        (None, None) => true,
        (Some(b'*'), _) => glob(&pattern[1..], name) || (!name.is_empty() && glob(pattern, &name[1..])),
        (Some(b'?'), Some(_)) => glob(&pattern[1..], &name[1..]),
        (Some(p), Some(n)) if p == n => glob(&pattern[1..], &name[1..]),
        _ => false,
    }
}

/// The entries directly inside DIR, sorted, each with its size (a
/// directory has no size).
pub(crate) fn children(tree: &Tree, dir: &str) -> Vec<(String, Option<usize>)> {
    let prefix = if dir.is_empty() {
        String::new()
    } else {
        format!("{dir}/")
    };
    let direct = |key: &String| {
        key.strip_prefix(&prefix)
            .filter(|rest| !rest.is_empty() && !rest.contains('/'))
            .map(str::to_owned)
    };
    let mut out: Vec<_> = tree
        .files
        .iter()
        .filter_map(|(k, v)| Some((direct(k)?, Some(v.len()))))
        .chain(tree.dirs.iter().filter_map(|k| Some((direct(k)?, None))))
        .collect();
    out.sort();
    out
}

pub(crate) fn listing(entries: &[(String, Option<usize>)], long: bool) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, size) in entries {
        if long {
            let (mode, size) = match size {
                Some(n) => ("-rw-r--r--", *n),
                None => ("drwxr-xr-x", 4096),
            };
            out.extend(format!("{mode} 1 ftp ftp {size:>8} Jan 01  2026 {name}\r\n").bytes());
        } else {
            out.extend(format!("{name}\r\n").bytes());
        }
    }
    out
}

fn to_crlf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for &b in bytes {
        if b == b'\n' {
            out.push(b'\r');
        }
        out.push(b);
    }
    out
}

fn from_crlf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
            continue;
        }
        out.push(b);
    }
    out
}

/// PORT h1,h2,h3,h4,p1,p2 (RFC 959) or EPRT |1|addr|port| (RFC 2428).
pub(crate) fn active(verb: &str, arg: &str) -> Option<SocketAddr> {
    if verb == "PORT" {
        let n: Vec<u8> = arg.split(',').map(|s| s.trim().parse().ok()).collect::<Option<_>>()?;
        let [a, b, c, d, hi, lo] = n[..] else { return None };
        return Some(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(a, b, c, d)),
            u16::from_be_bytes([hi, lo]),
        ));
    }
    let delim = arg.chars().next()?;
    let mut parts = arg.split(delim).skip(1);
    let (family, host, port) = (parts.next()?, parts.next()?, parts.next()?);
    let ip = match family {
        "1" => IpAddr::V4(host.parse::<Ipv4Addr>().ok()?),
        "2" => IpAddr::V6(host.parse::<Ipv6Addr>().ok()?),
        _ => return None,
    };
    Some(SocketAddr::new(ip, port.parse().ok()?))
}

enum Data {
    None,
    Passive,
    Active(SocketAddr),
}

/// Close each data connection already waiting on the passive listener.
/// Sessions run one at a time, and a client that asked for passive mode and
/// connected without transferring (curl -I does) leaves its connection
/// queued; the next transfer would otherwise accept that dead connection
/// instead of its own client's. A client connects only after it reads the
/// PASV or EPSV reply, so anything queued before the reply is stale.
fn discard_waiting(listener: &TcpListener) -> io::Result<()> {
    listener.set_nonblocking(true)?;
    let result = loop {
        match listener.accept() {
            Ok(_) => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break Ok(()),
            Err(e) => break Err(e),
        }
    };
    listener.set_nonblocking(false)?;
    result
}

pub(crate) fn session(stream: TcpStream, shared: &Shared) -> io::Result<()> {
    let mut input = BufReader::new(&stream);
    let mut out = &stream;
    let peer = stream.peer_addr()?.ip().to_canonical();
    out.write_all(b"220 Fixture FTP server ready.\r\n")?;
    let mut cwd = String::new();
    let mut binary = false;
    let mut data = Data::None;
    loop {
        let mut line = Vec::new();
        if input.by_ref().take(4096).read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        let line = String::from_utf8_lossy(&line);
        let line = line.trim_end_matches(['\r', '\n']);
        let (verb, arg) = line.split_once(' ').unwrap_or((line, ""));
        let verb = verb.to_ascii_uppercase();
        let reply: Vec<u8> = match verb.as_str() {
            "USER" => b"331 Password required.\r\n".to_vec(),
            "PASS" => b"230 Login successful.\r\n".to_vec(),
            "ACCT" | "NOOP" | "MODE" | "STRU" | "ALLO" => b"200 OK.\r\n".to_vec(),
            "OPTS" => b"200 OK.\r\n".to_vec(),
            "SYST" => b"215 UNIX Type: L8\r\n".to_vec(),
            "FEAT" => b"211-Features:\r\n EPSV\r\n PASV\r\n SIZE\r\n MDTM\r\n211 End\r\n".to_vec(),
            "PWD" | "XPWD" => format!("257 \"/{cwd}\" is the current directory.\r\n").into_bytes(),
            "TYPE" => {
                binary = arg.eq_ignore_ascii_case("I") || arg.eq_ignore_ascii_case("L 8");
                format!("200 Type set to {}.\r\n", if binary { "I" } else { "A" }).into_bytes()
            }
            "CWD" | "XCWD" | "CDUP" | "XCUP" => {
                let target = resolve(&cwd, if verb.ends_with("UP") { ".." } else { arg });
                if target.is_empty() || shared.tree.lock().unwrap().dirs.contains(&target) {
                    cwd = target;
                    b"250 Directory changed.\r\n".to_vec()
                } else {
                    b"550 No such directory.\r\n".to_vec()
                }
            }
            "PASV" => match shared.data.local_addr()? {
                SocketAddr::V4(a) => {
                    discard_waiting(&shared.data)?;
                    data = Data::Passive;
                    let [h1, h2, h3, h4] = a.ip().octets();
                    let [p1, p2] = a.port().to_be_bytes();
                    format!("227 Entering Passive Mode ({h1},{h2},{h3},{h4},{p1},{p2}).\r\n")
                        .into_bytes()
                }
                SocketAddr::V6(_) => b"522 Use EPSV.\r\n".to_vec(),
            },
            "EPSV" => {
                discard_waiting(&shared.data)?;
                data = Data::Passive;
                let port = shared.data.local_addr()?.port();
                format!("229 Entering Extended Passive Mode (|||{port}|).\r\n").into_bytes()
            }
            // The data connection goes only to the host the control
            // connection came from, so no client can aim the server at
            // another host (RFC 2577's bounce attack).
            "PORT" | "EPRT" => match active(&verb, arg) {
                Some(addr) if addr.ip().to_canonical() == peer => {
                    data = Data::Active(addr);
                    format!("200 {verb} command successful.\r\n").into_bytes()
                }
                Some(_) => b"501 Data address must be the client's own.\r\n".to_vec(),
                None => b"501 Bad address.\r\n".to_vec(),
            },
            "SIZE" | "MDTM" => {
                let path = resolve(&cwd, arg);
                match shared.tree.lock().unwrap().files.get(&path) {
                    Some(bytes) if verb == "SIZE" => format!("213 {}\r\n", bytes.len()).into_bytes(),
                    Some(_) => b"213 20260101000000\r\n".to_vec(),
                    None => b"550 No such file.\r\n".to_vec(),
                }
            }
            "DELE" => {
                let path = resolve(&cwd, arg);
                let mut tree = shared.tree.lock().unwrap();
                if tree.files.remove(&path).is_some() {
                    b"250 Deleted.\r\n".to_vec()
                } else {
                    b"550 No such file.\r\n".to_vec()
                }
            }
            "LIST" | "NLST" | "RETR" | "STOR" => {
                let payload = match transfer(&verb, arg, &cwd, binary, shared) {
                    Ok(payload) => payload,
                    Err(reply) => {
                        out.write_all(reply)?;
                        continue;
                    }
                };
                let mut connection = match std::mem::replace(&mut data, Data::None) {
                    Data::Passive => shared.data.accept()?.0,
                    Data::Active(addr) => TcpStream::connect(addr)?,
                    Data::None => {
                        out.write_all(b"425 Use PORT or PASV first.\r\n")?;
                        continue;
                    }
                };
                connection.set_read_timeout(Some(crate::fixture::IDLE))?;
                out.write_all(b"150 Opening data connection.\r\n")?;
                if let Some(bytes) = payload {
                    connection.write_all(&bytes)?;
                    connection.shutdown(Shutdown::Write)?;
                } else {
                    let mut bytes = Vec::new();
                    (&mut connection).take(16 << 20).read_to_end(&mut bytes)?;
                    let bytes = if binary { bytes } else { from_crlf(&bytes) };
                    let path = resolve(&cwd, arg);
                    shared.tree.lock().unwrap().files.insert(path, bytes);
                }
                drop(connection);
                b"226 Transfer complete.\r\n".to_vec()
            }
            "QUIT" => {
                out.write_all(b"221 Goodbye.\r\n")?;
                return Ok(());
            }
            _ => b"502 Command not implemented.\r\n".to_vec(),
        };
        out.write_all(&reply)?;
    }
}

/// The bytes to send for LIST, NLST, and RETR, or a request to receive, for STOR.
fn transfer(
    verb: &str,
    arg: &str,
    cwd: &str,
    binary: bool,
    shared: &Shared,
) -> Result<Option<Vec<u8>>, &'static [u8]> {
    let tree = shared.tree.lock().unwrap();
    // ls -l and dir send options before the path; the listing ignores them.
    let arg: Vec<&str> = arg.split(' ').filter(|w| !w.is_empty() && !w.starts_with('-')).collect();
    let arg = arg.join(" ");
    match verb {
        "RETR" => {
            let bytes = tree
                .files
                .get(&resolve(cwd, &arg))
                .ok_or(&b"550 No such file.\r\n"[..])?;
            Ok(Some(if binary { bytes.clone() } else { to_crlf(bytes) }))
        }
        "STOR" if arg.is_empty() => Err(b"501 Missing file name.\r\n"),
        "STOR" => Ok(None),
        _ => {
            let (dir, pattern) = match arg.rsplit_once('/') {
                _ if arg.is_empty() => (cwd.to_owned(), None),
                _ if tree.dirs.contains(&resolve(cwd, &arg)) => (resolve(cwd, &arg), None),
                Some((dir, name)) => (resolve(cwd, dir), Some(name.to_owned())),
                None => (cwd.to_owned(), Some(arg.clone())),
            };
            if !dir.is_empty() && !tree.dirs.contains(&dir) {
                return Err(b"550 No such directory.\r\n");
            }
            let mut entries = children(&tree, &dir);
            if let Some(pattern) = pattern {
                entries.retain(|(name, _)| glob(pattern.as_bytes(), name.as_bytes()));
                if entries.is_empty() {
                    return Err(b"550 No files found.\r\n");
                }
            }
            Ok(Some(listing(&entries, verb == "LIST")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_inside_the_root() {
        assert_eq!(resolve("a/b", "../c"), "a/c");
        assert_eq!(resolve("a", "/../../x"), "x");
        assert_eq!(resolve("", ".."), "");
    }

    #[test]
    fn listings_and_patterns() {
        let mut tree = Tree::default();
        tree.files.insert("b.txt".into(), b"bb".to_vec());
        tree.files.insert("d/inner".into(), b"i".to_vec());
        tree.dirs.insert("d".into());
        let entries = children(&tree, "");
        assert_eq!(entries, [("b.txt".into(), Some(2)), ("d".into(), None)]);
        assert_eq!(
            listing(&entries, true),
            b"-rw-r--r-- 1 ftp ftp        2 Jan 01  2026 b.txt\r\ndrwxr-xr-x 1 ftp ftp     4096 Jan 01  2026 d\r\n"
        );
        assert!(glob(b"*.t?t", b"b.txt") && !glob(b"*.dat", b"b.txt"));
        assert_eq!(to_crlf(b"a\nb"), b"a\r\nb");
        assert_eq!(from_crlf(b"a\r\nb\r"), b"a\nb\r");
    }

    /// A client that opens a passive data connection and does not transfer
    /// (curl -I does) must not leave it for the next transfer.
    #[test]
    fn an_unused_data_connection_is_discarded() {
        let control = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let data = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut tree = Tree::default();
        tree.files.insert("f".into(), b"body".to_vec());
        let (address, port) = (control.local_addr().unwrap(), data.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let shared = Shared::new(tree, data);
            for _ in 0..2 {
                session(control.accept().unwrap().0, &shared).unwrap();
            }
        });
        let talk = |lines: &[&str]| {
            let stream = TcpStream::connect(address).unwrap();
            let mut reader = BufReader::new(&stream);
            let mut reply = String::new();
            reader.read_line(&mut reply).unwrap();
            let mut body = Vec::new();
            for line in lines {
                (&stream).write_all(format!("{line}\r\n").as_bytes()).unwrap();
                reply.clear();
                reader.read_line(&mut reply).unwrap();
                if *line == "PASV" {
                    let stale = TcpStream::connect(port).unwrap();
                    drop(stale);
                } else if *line == "EPSV" {
                    let mut fresh = TcpStream::connect(port).unwrap();
                    fresh.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
                    (&stream).write_all(b"RETR f\r\n").unwrap();
                    fresh.read_to_end(&mut body).unwrap();
                }
            }
            // Read the remaining replies until the server closes, so closing
            // with unread replies does not reset the server's last write.
            reader.read_to_end(&mut Vec::new()).unwrap();
            body
        };
        assert!(talk(&["PASV", "QUIT"]).is_empty());
        assert_eq!(talk(&["EPSV", "QUIT"]), b"body");
        server.join().unwrap();
    }

    /// PORT and EPRT name the data address; only the control connection's
    /// own peer is accepted, so the server cannot be aimed at another host.
    #[test]
    fn active_data_goes_only_to_the_control_peer() {
        let control = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let passive = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let client_data = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut tree = Tree::default();
        tree.files.insert("f".into(), b"body".to_vec());
        let address = control.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let shared = Shared::new(tree, passive);
            session(control.accept().unwrap().0, &shared).unwrap();
        });
        let stream = TcpStream::connect(address).unwrap();
        let mut reader = BufReader::new(&stream);
        let mut reply = String::new();
        reader.read_line(&mut reply).unwrap();
        let mut ask = |line: &str| {
            (&stream).write_all(format!("{line}\r\n").as_bytes()).unwrap();
            let mut reply = String::new();
            reader.read_line(&mut reply).unwrap();
            reply
        };
        let [p1, p2] = client_data.local_addr().unwrap().port().to_be_bytes();
        let port = client_data.local_addr().unwrap().port();
        for refused in [
            "PORT 192,0,2,1,4,1".to_owned(),
            "PORT 10,0,2,15,4,1".to_owned(),
            "EPRT |1|192.0.2.1|1025|".to_owned(),
            format!("EPRT |2|::1|{port}|"),
        ] {
            assert_eq!(ask(&refused), "501 Data address must be the client's own.\r\n", "{refused}");
        }
        // A refused PORT leaves no active address behind.
        assert_eq!(ask("RETR f"), "425 Use PORT or PASV first.\r\n");
        assert_eq!(ask(&format!("PORT 127,0,0,1,{p1},{p2}")), "200 PORT command successful.\r\n");
        assert_eq!(ask("RETR f"), "150 Opening data connection.\r\n");
        let mut body = Vec::new();
        client_data.accept().unwrap().0.read_to_end(&mut body).unwrap();
        assert_eq!(body, b"body");
        // The transfer's own reply is the next line, ahead of QUIT's.
        assert_eq!(ask("QUIT"), "226 Transfer complete.\r\n");
        server.join().unwrap();
    }

    #[test]
    fn active_addresses() {
        assert_eq!(
            active("PORT", "127,0,0,1,4,1"),
            Some(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 1025))
        );
        assert_eq!(active("EPRT", "|2|::1|80|").unwrap().port(), 80);
        assert_eq!(active("PORT", "1,2,3"), None);
    }
}
