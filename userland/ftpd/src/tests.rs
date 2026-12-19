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
