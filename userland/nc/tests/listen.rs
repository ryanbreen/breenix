use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpStream, UdpSocket},
    process::{Child, Command, Stdio},
    time::Duration,
};

struct Listener(Child);

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn port_zero_announces_a_reachable_listener() {
    let timeout = Some(Duration::from_secs(5));
    for flags in ["-lv", "-luv"] {
        let mut nc = Listener(
            Command::new(env!("CARGO_BIN_EXE_nc"))
                .args([flags, "127.0.0.1", "0"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let err = nc.0.stderr.as_mut().unwrap();
        assert!(bu_inet::ready(err, false, timeout).unwrap().0);
        let mut line = String::new();
        BufReader::new(err).read_line(&mut line).unwrap();
        let port: u16 = line
            .trim_end()
            .strip_prefix("Listening on 127.0.0.1 ")
            .unwrap_or_else(|| panic!("{flags}: {line}"))
            .parse()
            .unwrap();
        assert_ne!(port, 0);

        let addr = (Ipv4Addr::LOCALHOST, port);
        if flags == "-lv" {
            TcpStream::connect(addr).unwrap().write_all(b"x").unwrap();
        } else {
            let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            socket.send_to(b"x", addr).unwrap();
        }
        let out = nc.0.stdout.as_mut().unwrap();
        assert!(bu_inet::ready(out, false, timeout).unwrap().0);
        let mut byte = [0];
        out.read_exact(&mut byte).unwrap();
        assert_eq!(&byte, b"x");
    }
}
