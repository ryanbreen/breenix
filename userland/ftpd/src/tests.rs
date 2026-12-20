use std::{
    fs,
    io::{Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    os::unix::ffi::OsStrExt,
};

#[test]
fn active_store_and_passive_retrieve_binary_path() {
    let mut path = std::ffi::OsString::from(format!("ftpd-{}-", std::process::id()));
    path.push(std::ffi::OsStr::from_bytes(b"\xff"));
    let name = path.as_bytes();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let ctl = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        (&stream).write_all(b"220 test\r\n").unwrap();
        super::transfer::serve(std::io::BufReader::new(stream), false, false).unwrap();
    });
    let mut ftp = bu_ftp::Session::open(ctl, false, false).unwrap();
    ftp.set_type(true).unwrap();
    ftp.transfer(b"STOR", Some(name), |mut data| {
        data.write_all(b"\x00\xff\r\n")
    })
    .unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"\x00\xff\r\n");
    ftp.expect(b"EPSV", Some(b"ALL"), b'2').unwrap();
    ftp.expect(b"PASV", None, b'5').unwrap();
    ftp.passive = true;
    let mut result = Vec::new();
    ftp.transfer(b"RETR", Some(name), |mut data| {
        data.read_to_end(&mut result)
    })
    .unwrap();
    fs::remove_file(&path).unwrap();
    assert_eq!(result, b"\x00\xff\r\n");
    ftp.expect(b"QUIT", None, b'2').unwrap();
    server.join().unwrap();
}

fn control() -> (bu_ftp::Session, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let ctl = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        (&stream).write_all(b"220 test\r\n").unwrap();
        super::transfer::serve(std::io::BufReader::new(stream), false, false).unwrap();
    });
    (bu_ftp::Session::open(ctl, false, false).unwrap(), server)
}

#[test]
fn missing_retr_refused_before_preliminary_reply() {
    let (mut ftp, server) = control();
    ftp.expect(b"EPSV", None, b'2').unwrap();
    ftp.expect(b"RETR", Some(b"Cargo.toml/missing"), b'5')
        .unwrap();
    ftp.expect(b"QUIT", None, b'2').unwrap();
    server.join().unwrap();
}

#[test]
fn status_uses_control_connection() {
    let (mut ftp, server) = control();
    ftp.expect(b"STAT", None, b'2').unwrap();
    ftp.expect(b"STAT", Some(b"Cargo.toml"), b'2').unwrap();
    ftp.expect(b"STAT", Some(b"Cargo.toml/missing"), b'5')
        .unwrap();
    ftp.expect(b"QUIT", None, b'2').unwrap();
    server.join().unwrap();
}

#[test]
fn binary_type_before_login() {
    let mut binary = false;
    assert_eq!(
        super::transfer::common(b"TYPE", b"I", &mut binary),
        Some(b"200 Binary\r\n".as_slice())
    );
    assert!(binary);
}

#[test]
fn failed_fork_does_not_end_daemon() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let first = TcpStream::connect(address).unwrap();
    let second = TcpStream::connect(address).unwrap();
    let mut fail = true;
    let accepted = super::accept_session(
        listener,
        || {
            if std::mem::take(&mut fail) {
                Err(std::io::ErrorKind::WouldBlock.into())
            } else {
                Ok(bu_sys::shell::Fork::Child)
            }
        },
        |_| Ok(None),
    )
    .unwrap();
    assert_ne!(first.local_addr().unwrap(), accepted.peer_addr().unwrap());
    assert_eq!(second.local_addr().unwrap(), accepted.peer_addr().unwrap());
}

#[test]
fn list_flags_and_remote_patterns() {
    let (mut ftp, server) = control();
    for (verb, arg, name) in [
        (
            b"NLST",
            b"src/t*.rs".as_slice(),
            b"src/transfer.rs".as_slice(),
        ),
        (b"LIST", b"-la", b"Cargo.toml"),
    ] {
        let mut result = Vec::new();
        ftp.transfer(verb, Some(arg), |mut stream| {
            stream.read_to_end(&mut result)
        })
        .unwrap();
        assert!(result.windows(name.len()).any(|s| s == name));
    }
    ftp.expect(b"QUIT", None, b'2').unwrap();
    server.join().unwrap();
}

#[test]
fn followup_admission() {
    use bu_sys::shell::Fork;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let clients: Vec<_> = (0..48).map(|_| TcpStream::connect(addr).unwrap()).collect();
    let mut forks = 0;
    let mut calls = 0;
    let result = super::accept_session(
        listener,
        || {
            forks += 1;
            Ok(Fork::Parent(forks))
        },
        |hang| {
            assert!(!hang, "full daemon must keep accepting");
            calls += 1;
            if calls == clients.len() - 1 {
                return Err(std::io::ErrorKind::Other.into());
            }
            Ok(None)
        },
    );
    assert!(result.is_err());
    assert_eq!(forks, 8);
    for mut stream in &clients[forks as usize..clients.len() - 1] {
        let mut code = [0; 4];
        stream.read_exact(&mut code).unwrap();
        assert_eq!(&code, b"421 ");
    }
}

fn raw_control() -> std::io::BufReader<TcpStream> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();
    let stream = listener.accept().unwrap().0;
    std::thread::spawn(move || {
        super::transfer::serve(std::io::BufReader::new(stream), false, true)
    });
    std::io::BufReader::new(client)
}

#[test]
fn followup_telnet() {
    let mut c = raw_control();
    c.get_mut()
        .write_all(b"\xff\xfd\x03\xff\xfb\x01NOOP\r\n\xff\xf4\xff\xf2ABOR\r\n")
        .unwrap();
    let mut response = [0; 6];
    c.read_exact(&mut response).unwrap();
    assert_eq!(response, [255, 252, 3, 255, 254, 1]);
    c.get_mut().write_all(b"\xff\xf4\xf2ABOR\r\n").unwrap();
    for code in [b"200", b"225", b"225"] {
        assert!(bu_ftp::reply(&mut c, std::io::sink())
            .unwrap()
            .starts_with(code));
    }
}

#[test]
fn pipelined_commands_follow_transfer_reply() {
    let mut c = raw_control();
    c.get_mut().write_all(b"EPSV\r\n").unwrap();
    let port = bu_ftp::passive_port(&bu_ftp::reply(&mut c, std::io::sink()).unwrap()).unwrap();
    let mut data = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    c.get_mut()
        .write_all(b"RETR Cargo.toml\r\nNOOP\r\nQUIT\r\n")
        .unwrap();
    let mut got = Vec::new();
    data.read_to_end(&mut got).unwrap();
    assert_eq!(got, fs::read("Cargo.toml").unwrap());
    for code in [b"150", b"226", b"200", b"221"] {
        let line = bu_ftp::reply(&mut c, std::io::sink()).unwrap();
        assert_eq!(&line[..3], code);
    }
    assert_eq!(c.read(&mut [0]).unwrap(), 0);
}

#[test]
fn followup_interrupt() {
    let path = format!("big-{}", std::process::id());
    fs::File::create(&path).unwrap().set_len(40 << 30).unwrap();
    let mut c = raw_control();
    c.get_mut().write_all(b"EPSV\r\n").unwrap();
    let port = bu_ftp::passive_port(&bu_ftp::reply(&mut c, std::io::sink()).unwrap()).unwrap();
    let mut data = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    data.set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();
    write!(c.get_mut(), "RETR {path}\r\n").unwrap();
    assert!(bu_ftp::reply(&mut c, std::io::sink())
        .unwrap()
        .starts_with(b"150"));
    fs::remove_file(path).unwrap();
    data.read_exact(&mut [0; 1]).unwrap();
    c.get_mut().write_all(b"STAT\r\n").unwrap();
    let progress = bu_ftp::reply(&mut c, std::io::sink()).unwrap();
    assert!(progress.starts_with(b"213 ") && progress.windows(5).any(|w| w == b"bytes"));
    // TCP may have removed the urgent DM octet from the in-band stream.
    c.get_mut()
        .write_all(b"\xff\xf4\xffABOR\r\nPWD\r\n")
        .unwrap();
    for code in [b"426", b"226", b"257"] {
        assert!(bu_ftp::reply(&mut c, std::io::sink())
            .unwrap()
            .starts_with(code));
    }
    c.get_mut().write_all(b"EPSV\r\n").unwrap();
    let port = bu_ftp::passive_port(&bu_ftp::reply(&mut c, std::io::sink()).unwrap()).unwrap();
    let mut small = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    c.get_mut().write_all(b"RETR Cargo.toml\r\n").unwrap();
    assert!(bu_ftp::reply(&mut c, std::io::sink())
        .unwrap()
        .starts_with(b"150"));
    let mut got = Vec::new();
    small.read_to_end(&mut got).unwrap();
    assert_eq!(got, fs::read("Cargo.toml").unwrap());
    assert!(bu_ftp::reply(&mut c, std::io::sink())
        .unwrap()
        .starts_with(b"226"));
}

#[test]
fn followup_directory_status() {
    let mut c = raw_control();
    c.get_mut().write_all(b"STAT src\r\nNOOP\r\n").unwrap();
    let mut status = Vec::new();
    bu_ftp::reply(&mut c, &mut status).unwrap();
    assert!(status.windows(12).any(|w| w == b" transfer.rs"));
    assert!(bu_ftp::reply(&mut c, std::io::sink())
        .unwrap()
        .starts_with(b"200"));
}

#[test]
fn followup_list_names() {
    let name = format!("x[1]-{}.txt", std::process::id());
    fs::write(&name, []).unwrap();
    let (mut ftp, server) = control();
    for verb in [b"LIST", b"NLST"] {
        for (arg, names) in [
            (name.as_str(), vec![name.as_str()]),
            ("src/{lib,main}.rs", vec!["src/lib.rs", "src/main.rs"]),
            ("s*/main.rs", vec!["src/main.rs"]),
            ("~", vec!["Cargo.toml"]),
            ("-lt", vec!["Cargo.toml"]),
            ("-R", vec!["Cargo.toml"]),
        ] {
            let mut result = Vec::new();
            let reply = ftp.transfer(verb, Some(arg.as_bytes()), |mut stream| {
                stream.read_to_end(&mut result)
            });
            if reply.is_err() {
                fs::remove_file(&name).unwrap()
            }
            reply.unwrap();
            for n in names {
                assert!(result.windows(n.len()).any(|w| w == n.as_bytes()), "{arg}");
            }
        }
    }
    fs::remove_file(name).unwrap();
    ftp.expect(b"QUIT", None, b'2').unwrap();
    server.join().unwrap();
}

#[test]
fn login_deadline_covers_buffered_commands() {
    use std::time::{Duration, Instant};
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let mut input = std::io::BufReader::new(listener.accept().unwrap().0);
    client.write_all(b"NOOP\r\nNOOP\r\n").unwrap();
    let mut bytes = Vec::new();
    assert!(super::transfer::login_line(
        &mut input,
        &mut bytes,
        Instant::now() + Duration::from_secs(60)
    )
    .unwrap());
    assert_eq!(bytes, b"NOOP");
    assert_eq!(
        super::transfer::login_line(&mut input, &mut bytes, Instant::now())
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::TimedOut
    );
}
