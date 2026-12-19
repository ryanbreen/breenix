use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpStream},
    process::{Command, Stdio},
    time::Duration,
};
#[test]
fn dispatch_configured_argv_and_socket() {
    let base = std::env::temp_dir().join(format!("inetd-{}", std::process::id()));
    std::fs::create_dir(&base).unwrap();
    let config = base.join("services");
    let local = Ipv4Addr::LOCALHOST;
    let uid = bu_sys::user_ids().1;
    std::fs::write(
        &config,
        format!("{local}:\n0 stream tcp nowait.2 {uid} /bin/cat\n  cat -u\n"),
    )
    .unwrap();
    let mut server = Command::new(env!("CARGO_BIN_EXE_inetd"))
        .args(["-d", "--once"])
        .arg(config)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut msg = String::new();
    BufReader::new(server.stderr.take().unwrap())
        .read_line(&mut msg)
        .unwrap();
    let port = msg
        .trim()
        .rsplit(':')
        .next()
        .unwrap()
        .parse::<u16>()
        .expect("missing listener announcement");
    let mut stream = TcpStream::connect((local, port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream.write_all(b"wire\xff").unwrap();
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    let mut buf = Vec::new();
    stream.take(16).read_to_end(&mut buf).unwrap();
    assert_eq!(buf, b"wire\xff");
    assert!(server.wait().unwrap().success());
    std::fs::remove_dir_all(base).unwrap();
}
