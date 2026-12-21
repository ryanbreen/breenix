use std::{
    ffi::OsStr,
    fs,
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    os::unix::{
        ffi::OsStrExt,
        fs::{symlink, PermissionsExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command},
    time::Duration,
};

struct Export(PathBuf);
impl Export {
    fn new(case: &str) -> Self {
        let path = std::env::temp_dir().join(format!("tftpd-{case}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o777)).unwrap();
        Self(path)
    }
}
impl Drop for Export {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

struct Client {
    socket: UdpSocket,
    peer: SocketAddr,
    server: Child,
}
impl Client {
    fn request(root: &Path, flags: &[&str], packet: &[u8]) -> Self {
        let listener = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let peer = listener.local_addr().unwrap();
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        socket.send_to(packet, peer).unwrap();
        let server = Command::new(env!("CARGO_BIN_EXE_tftpd"))
            .args(flags)
            .arg(root)
            .stdin(std::os::fd::OwnedFd::from(listener))
            .spawn()
            .unwrap();
        Client {
            socket,
            peer,
            server,
        }
    }
    fn receive(&mut self) -> Vec<u8> {
        let mut buf = [0; 1024];
        let (n, addr) = self.socket.recv_from(&mut buf).unwrap();
        self.peer = addr;
        buf[..n].to_vec()
    }
    fn send(&self, packet: &[u8]) {
        self.socket.send_to(packet, self.peer).unwrap();
    }
    fn finish(&mut self) {
        assert!(self.server.wait().unwrap().success());
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        if self.server.try_wait().unwrap().is_none() {
            let _ = self.server.kill();
            let _ = self.server.wait();
        }
    }
}

#[test]
fn options_and_exact_block() {
    let root = Export::new("read");
    // APFS rejects ill-formed UTF-8 at file creation.
    let name: &[u8] = if cfg!(target_os = "macos") {
        b"data"
    } else {
        b"data\xff"
    };
    let file = root.0.join(OsStr::from_bytes(name));
    fs::write(&file, b"1234567\xff").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    let mut c = Client::request(
        &root.0,
        &[],
        &[
            b"\0\x01",
            name,
            b"\0OcTet\0blksize\x008\0unknown\0x\0timeout\x002\0tsize\x000\0",
        ]
        .concat(),
    );
    let listener = c.peer;
    assert_eq!(
        c.receive(),
        b"\0\x06blksize\x008\0timeout\x002\0tsize\x008\0"
    );
    assert_ne!(c.peer, listener);
    c.send(b"\0\x04\0\0");
    assert_eq!(c.receive(), b"\0\x03\0\x011234567\xff");
    c.send(b"\0\x04\0\x01");
    assert_eq!(c.receive(), b"\0\x03\0\x02");
    c.send(b"\0\x04\0\x02");
    c.finish();
}

#[test]
fn create_and_split_netascii() {
    let root = Export::new("write");
    let q = b"\0\x02file\0netascii\0blksize\x008\0";
    let mut c = Client::request(&root.0, &[], q);
    assert_eq!(&c.receive()[..2], b"\0\x05");
    assert!(!root.0.join("file").exists());
    c.finish();
    let mut c = Client::request(&root.0, &["-c"], q);
    assert_eq!(c.receive(), b"\0\x06blksize\x008\0");
    c.send(b"\0\x03\0\x01abcdefg\r");
    assert_eq!(c.receive(), b"\0\x04\0\x01");
    c.send(b"\0\x03\0\x02\nx\r\0");
    assert_eq!(c.receive(), b"\0\x04\0\x02");
    c.finish();
    assert_eq!(fs::read(root.0.join("file")).unwrap(), b"abcdefg\nx\r");
}

#[test]
fn directory_escape_denied() {
    let root = Export::new("deny");
    fs::create_dir(root.0.join("dir")).unwrap();
    symlink("..", root.0.join("dir/link")).unwrap();
    for name in [b"dir/link/data".as_slice(), b"dir/../data"] {
        let mut c = Client::request(&root.0, &["-c"], &[b"\0\x02", name, b"\0octet\0"].concat());
        assert_eq!(&c.receive()[..4], b"\0\x05\0\x02");
        c.finish();
    }
    assert!(!root.0.join("data").exists());
}

#[test]
fn inherited_listener_serves_a_second_peer_while_first_is_idle() {
    let root = Export::new("parallel");
    let file = root.0.join("data");
    fs::write(&file, b"x").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    let mut first = Client::request(&root.0, &[], b"\0\x01data\0octet\0timeout\x00255\0");
    let listener = first.peer;
    first.receive();
    let other = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    other
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    other.send_to(b"\0\x01data\0octet\0", listener).unwrap();
    let mut buf = [0; 6];
    let (n, addr) = other.recv_from(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"\0\x03\0\x01x");
    other.send_to(b"\0\x04\0\x01", addr).unwrap();
    first.send(b"\0\x04\0\x01");
    first.finish();
}

#[test]
fn lost_data_is_retransmitted() {
    let root = Export::new("retry");
    let file = root.0.join("data");
    fs::write(&file, b"x").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    let mut c = Client::request(&root.0, &[], b"\0\x01data\0octet\0timeout\x001\0");
    assert_eq!(c.receive(), b"\0\x06timeout\x001\0");
    c.send(b"\0\x04\0\0");
    let data = c.receive();
    assert_eq!(data, b"\0\x03\0\x01x");
    c.send(b"\0\x04\0\0");
    assert_eq!(c.receive(), data);
    c.send(b"\0\x04\0\x01");
    c.finish();
}

// RFC 1350 §4. Unanswered first packets must yield to a new TID.
#[test]
fn busy_listener_allows_retry() {
    use std::os::fd::AsFd;
    let root = Export::new("retry");
    let file = root.0.join("data");
    fs::write(&file, b"x").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    let q = b"\0\x01data\0octet\0timeout\x005\0";
    let mut client = Client::request(&root.0, &[], q);
    let listener = client.peer;
    // ACK each negotiation so none of the seven workers can be evicted.
    for i in 0..7 {
        if i != 0 {
            client.socket.send_to(q, listener).unwrap();
        }
        assert_eq!(client.receive(), b"\0\x06timeout\x005\0");
        client.send(b"\0\x04\0\0");
        assert_eq!(client.receive(), b"\0\x03\0\x01x");
    }
    let next = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    next.send_to(q, listener).unwrap();
    assert!(!bu_sys::terminal::poll_inputs(&[next.as_fd()], 250).unwrap()[0]);
    client.send(b"\0\x04\0\x01");
    for _ in 0..3 {
        next.send_to(q, listener).unwrap();
        if bu_sys::terminal::poll_inputs(&[next.as_fd()], 500).unwrap()[0] {
            let mut buf = [0; 32];
            let (n, _) = next.recv_from(&mut buf).unwrap();
            assert_eq!(&buf[..n], b"\0\x06timeout\x005\0");
            return;
        }
    }
    panic!("retry unanswered after a worker finished");
}

#[test]
fn followup_silent_requests() {
    let root = Export::new("silent");
    let file = root.0.join("data");
    fs::write(&file, b"x").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    let q = b"\0\x01data\0octet\0timeout\x005\0";
    let mut first = Client::request(&root.0, &[], q);
    let listener = first.peer;
    assert_eq!(first.receive(), b"\0\x06timeout\x005\0");
    let mut peers = Vec::new();
    for _ in 0..16 {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        socket.send_to(q, listener).unwrap();
        let mut buf = [0; 32];
        let (n, tid) = socket.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"\0\x06timeout\x005\0");
        peers.push((socket, tid));
    }
    let (last, tid) = peers.last().unwrap();
    last.send_to(b"\0\x04\0\0", tid).unwrap();
    let mut data = [0; 6];
    assert_eq!(last.recv_from(&mut data).unwrap(), (5, *tid));
    assert_eq!(&data[..5], b"\0\x03\0\x01x");
    last.send_to(b"\0\x04\0\x01", tid).unwrap();
    // Only the newest eight can still hold a socket.
    for (socket, addr) in &peers[..8] {
        socket.send_to(b"\0\x04\0\0", addr).unwrap();
    }
    use std::os::fd::AsFd;
    let old: Vec<_> = peers[..8].iter().map(|(s, _)| s.as_fd()).collect();
    assert!(!bu_sys::terminal::poll_inputs(&old, 250)
        .unwrap()
        .contains(&true));
}

// inetd.conf(5) allows 40 launches per minute. Check for spurious
// retransmissions in the half-second gap between single-block downloads.
#[test]
fn followup_spaced_downloads() {
    let root = Export::new("spaced");
    let file = root.0.join("data");
    fs::write(&file, b"x").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    let q = b"\0\x01data\0octet\0";
    let mut c = Client::request(&root.0, &[], q);
    let listener = c.peer;
    for i in 0..45 {
        if i > 0 {
            c.socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            c.socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            c.socket.send_to(q, listener).unwrap();
        }
        assert_eq!(c.receive(), b"\0\x03\0\x01x");
        c.send(b"\0\x04\0\x01");
        use std::os::fd::AsFd;
        assert!(!bu_sys::terminal::poll_inputs(&[c.socket.as_fd()], 500).unwrap()[0]);
        assert!(
            c.server.try_wait().unwrap().is_none(),
            "exit after download {i}"
        );
    }
    c.finish();
}

// The reference refuses no missing directory, so this diagnostic stays the
// one tftpd printed before the conventions round, not a new uncaptured one.
#[test]
fn missing_directory_keeps_its_diagnostic() {
    let done = Command::new(env!("CARGO_BIN_EXE_tftpd"))
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(done.status.code(), Some(1));
    assert!(done.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&done.stderr),
        "tftpd: specify export directories, exactly one with -s\n"
    );
}
