//! A root reply supplies glue. The next query must go directly to that
//! address without recursion, even when the first resolver offered it.
use std::{
    net::{Ipv4Addr, UdpSocket},
    process::Command,
    time::Duration,
};
#[test]
fn follows_glue() {
    let s = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let port = s.local_addr().unwrap().port();
    let worker = std::thread::spawn(move || {
        for root in [true, false] {
            let mut b = [0; 512];
            let (n, addr) = s.recv_from(&mut b).unwrap();
            let question: &[u8] = if root {
                b"\0\0\x02\0\x01"
            } else {
                b"\0\0\x0f\0\x01"
            };
            assert!(n >= 17);
            assert_eq!(&b[12..17], question);
            assert_eq!(b[2] & 1, u8::from(root));
            let mut reply = b[..17].to_vec();
            reply[2..12].copy_from_slice(&[132, 0, 0, 1, 0, 1, 0, 0, 0, u8::from(root)]);
            if root {
                reply.extend(b"\0\0\x02\0\x01\0\0\0\x10\0\x01\0");
                reply.extend(b"\0\0\x01\0\x01\0\0\0\x10\0\x04");
                reply.extend(Ipv4Addr::LOCALHOST.octets());
            } else {
                reply.extend(b"\0\0\x0f\0\x01\0\0\0\x10\0\x03\0\x09\0")
            }
            s.send_to(&reply, addr).unwrap();
        }
    });
    let out = Command::new(env!("CARGO_BIN_EXE_dig"))
        .args([
            "+trace",
            "+short",
            "-p",
            &port.to_string(),
            &format!("@{}", Ipv4Addr::LOCALHOST),
            ".",
            "MX",
        ])
        .output()
        .unwrap();
    worker.join().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    let mut lines = text.split_terminator('\n');
    for record in ["NS .", "MX 9 ."] {
        let prefix = format!("{record} from server {} in ", Ipv4Addr::LOCALHOST);
        let elapsed = lines
            .next()
            .unwrap()
            .strip_prefix(&prefix)
            .unwrap()
            .strip_suffix(" ms.")
            .unwrap();
        elapsed.parse::<u128>().unwrap();
    }
    assert!(lines.next().is_none());
    assert!(text.ends_with('\n'));
}
