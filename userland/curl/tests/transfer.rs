use std::{
    io::{Read, Write},
    net::{Ipv4Addr, TcpListener},
    process::{Command, Output},
};

fn peer(args: &[&str], response: &[u8]) -> (Output, String) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let mut child = Command::new(env!("CARGO_BIN_EXE_curl"))
        .args(args)
        .arg(url)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut socket = loop {
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(
                    child.try_wait().unwrap().is_none(),
                    "client exited before request"
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(e) => panic!("{e}"),
        }
    };
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        socket.read_exact(&mut byte).unwrap();
        request.push(byte[0]);
    }
    socket.write_all(response).unwrap();
    drop(socket);
    (
        child.wait_with_output().unwrap(),
        String::from_utf8(request).unwrap(),
    )
}

#[test]
fn partial_response_reports_status() {
    let (out, _) = peer(
        &["-sw", "%{http_code}"],
        b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nx",
    );
    assert_eq!(out.status.code(), Some(18));
    assert_eq!(out.stdout, b"x200");
}
