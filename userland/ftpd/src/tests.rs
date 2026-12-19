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
    let accepted = super::accept_session(listener, || {
        if std::mem::take(&mut fail) {
            Err(std::io::ErrorKind::WouldBlock.into())
        } else {
            Ok(bu_sys::shell::Fork::Child)
        }
    })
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
