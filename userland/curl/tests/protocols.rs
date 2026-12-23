//! Uploads with -T, and the ftp:// and tftp:// schemes (#4340, #4341).
//! Each peer records what curl sends. The expected FTP command sequences
//! are the reference's, recorded with -v against the net-edit fixture.
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, UdpSocket},
    process::{Command, Output, Stdio},
    thread,
    time::Duration,
};

fn curl(args: &[&str], dir: &std::path::Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_curl"))
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}
fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("curl-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("hello.txt"), b"hello from the bench\n").unwrap();
    dir
}

/// A one-session FTP server over a fixed tree: `/readme.txt` and
/// `/data/words.txt`. It answers as the net-edit fixture does and returns
/// the commands it received and the bytes of any STOR.
/// The commands an FTP peer received, and the bytes of any STOR.
type Session = (Vec<String>, Vec<u8>);
fn ftp_peer() -> (String, thread::JoinHandle<Session>) {
    let control = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let data = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let url = format!("ftp://{}", control.local_addr().unwrap());
    let handle = thread::spawn(move || {
        let (stream, _) = control.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut input = BufReader::new(&stream);
        let mut out = &stream;
        let mut seen = Vec::new();
        let mut stored = Vec::new();
        let mut cwd = String::new();
        out.write_all(b"220 ready.\r\n").unwrap();
        loop {
            let mut line = String::new();
            if input.read_line(&mut line).unwrap() == 0 {
                break;
            }
            let line = line.trim_end().to_owned();
            seen.push(line.clone());
            let (verb, arg) = line.split_once(' ').unwrap_or((&line, ""));
            let file = |name: &str| match (cwd.as_str(), name) {
                ("", "readme.txt") => Some(&b"seed exchange\n"[..]),
                ("data", "words.txt") => Some(&b"marigold\nborage\n"[..]),
                _ => None,
            };
            let reply: Vec<u8> = match verb {
                "USER" => b"331 Password required.\r\n".to_vec(),
                "PASS" => b"230 Login successful.\r\n".to_vec(),
                "PWD" => b"257 \"/\" is the current directory.\r\n".to_vec(),
                "CWD" if arg == "data" || arg == "/" => {
                    cwd = if arg == "/" {
                        String::new()
                    } else {
                        arg.into()
                    };
                    b"250 Directory changed.\r\n".to_vec()
                }
                "CWD" => b"550 No such directory.\r\n".to_vec(),
                "EPSV" => format!(
                    "229 Entering Extended Passive Mode (|||{}|).\r\n",
                    data.local_addr().unwrap().port()
                )
                .into_bytes(),
                "TYPE" => format!("200 Type set to {arg}.\r\n").into_bytes(),
                "SIZE" => match file(arg) {
                    Some(b) => format!("213 {}\r\n", b.len()).into_bytes(),
                    None => b"550 No such file.\r\n".to_vec(),
                },
                "MDTM" => match file(arg) {
                    Some(_) => b"213 20260101000000\r\n".to_vec(),
                    None => b"550 No such file.\r\n".to_vec(),
                },
                "RETR" | "LIST" | "NLST" | "STOR" => {
                    let payload: Option<Vec<u8>> = match verb {
                        "RETR" => file(arg).map(<[u8]>::to_vec),
                        "LIST" => {
                            Some(b"-rw-r--r-- 1 ftp ftp 9 Jan 01  2026 words.txt\r\n".to_vec())
                        }
                        "NLST" => Some(b"words.txt\r\n".to_vec()),
                        _ => Some(Vec::new()),
                    };
                    let Some(payload) = payload else {
                        out.write_all(b"550 No such file.\r\n").unwrap();
                        continue;
                    };
                    let (mut conn, _) = data.accept().unwrap();
                    out.write_all(b"150 Opening data connection.\r\n").unwrap();
                    if verb == "STOR" {
                        conn.read_to_end(&mut stored).unwrap();
                    } else {
                        conn.write_all(&payload).unwrap();
                    }
                    drop(conn);
                    b"226 Transfer complete.\r\n".to_vec()
                }
                _ => b"502 Command not implemented.\r\n".to_vec(),
            };
            out.write_all(&reply).unwrap();
        }
        (seen, stored)
    });
    (url, handle)
}
fn login(rest: &[&str]) -> Vec<String> {
    ["USER anonymous", "PASS ftp@example.com", "PWD"]
        .iter()
        .chain(rest)
        .map(|s| s.to_string())
        .collect()
}

#[test]
fn ftp_download_listing_and_names() {
    let dir = scratch("ftp-get");
    let (url, peer) = ftp_peer();
    let out = curl(
        &[
            "-sS",
            "-w",
            "%{http_code} %{size_download}\n",
            &format!("{url}/data/words.txt"),
        ],
        &dir,
    );
    assert_eq!(out.stdout, b"marigold\nborage\n226 16\n");
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        peer.join().unwrap().0,
        login(&[
            "CWD data",
            "EPSV",
            "TYPE I",
            "SIZE words.txt",
            "RETR words.txt"
        ])
    );

    let (url, peer) = ftp_peer();
    let out = curl(&["-sS", "-l", &format!("{url}/data/")], &dir);
    assert_eq!(out.stdout, b"words.txt\n");
    assert_eq!(
        peer.join().unwrap().0,
        login(&["CWD data", "EPSV", "TYPE A", "NLST"])
    );

    let (url, peer) = ftp_peer();
    let out = curl(&["-sS", &format!("{url}/")], &dir);
    assert_eq!(
        out.stdout,
        b"-rw-r--r-- 1 ftp ftp 9 Jan 01  2026 words.txt\n"
    );
    assert_eq!(peer.join().unwrap().0, login(&["EPSV", "TYPE A", "LIST"]));

    let (url, peer) = ftp_peer();
    let out = curl(&["-sS", "-O", &format!("{url}//readme.txt")], &dir);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        std::fs::read(dir.join("readme.txt")).unwrap(),
        b"seed exchange\n"
    );
    assert_eq!(
        peer.join().unwrap().0,
        login(&[
            "CWD /",
            "EPSV",
            "TYPE I",
            "SIZE readme.txt",
            "RETR readme.txt"
        ])
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn ftp_errors_match_the_reference() {
    let dir = scratch("ftp-err");
    let (url, peer) = ftp_peer();
    let out = curl(
        &["-sS", "-w", "%{http_code}\n", &format!("{url}/missing.txt")],
        &dir,
    );
    assert_eq!(out.status.code(), Some(78));
    assert_eq!(out.stdout, b"550\n");
    assert_eq!(out.stderr, b"curl: (78) The file does not exist\n");
    assert_eq!(
        peer.join().unwrap().0,
        login(&["EPSV", "TYPE I", "SIZE missing.txt"])
    );

    let (url, peer) = ftp_peer();
    let out = curl(&["-sS", &format!("{url}/nodir/x.txt")], &dir);
    assert_eq!(out.status.code(), Some(9));
    assert_eq!(
        out.stderr,
        b"curl: (9) Server denied you to change to the given directory\n"
    );
    assert_eq!(peer.join().unwrap().0, login(&["CWD nodir"]));

    let (url, peer) = ftp_peer();
    let out = curl(&["-sS", "-r", "2-5", &format!("{url}/readme.txt")], &dir);
    assert_eq!(out.status.code(), Some(31));
    assert_eq!(out.stderr, b"curl: (31) Couldn't use REST\n");
    assert!(peer.join().unwrap().0.contains(&"REST 2".to_owned()));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn ftp_head_and_header_dump() {
    let dir = scratch("ftp-head");
    let (url, peer) = ftp_peer();
    let out = curl(&["-sS", "-I", &format!("{url}/readme.txt")], &dir);
    assert_eq!(
        out.stdout,
        b"Last-Modified: Thu, 01 Jan 2026 00:00:00 GMT\r\nContent-Length: 14\r\n"
    );
    assert_eq!(
        peer.join().unwrap().0,
        login(&["MDTM readme.txt", "TYPE I", "SIZE readme.txt", "REST 0"])
    );

    let (url, peer) = ftp_peer();
    let out = curl(
        &[
            "-sS",
            "-D",
            "-",
            "-o",
            "/dev/null",
            &format!("{url}/readme.txt"),
        ],
        &dir,
    );
    let port = String::from_utf8(out.stdout.clone()).unwrap();
    assert!(
        port.starts_with("220 ready.\r\n331 Password required.\r\n"),
        "{port}"
    );
    assert!(port.ends_with("213 14\r\n150 Opening data connection.\r\n226 Transfer complete.\r\n"));
    peer.join().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn ftp_upload_appends_the_file_name() {
    let dir = scratch("ftp-put");
    let (url, peer) = ftp_peer();
    let out = curl(&["-sS", "-T", "hello.txt", &format!("{url}/data/")], &dir);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let (seen, stored) = peer.join().unwrap();
    assert_eq!(
        seen,
        login(&["CWD data", "EPSV", "TYPE I", "STOR hello.txt"])
    );
    assert_eq!(stored, b"hello from the bench\n");

    let out = curl(
        &[
            "-sS",
            "-w",
            "%{http_code}\n",
            "-T",
            "missing.txt",
            &format!("{url}/x"),
        ],
        &dir,
    );
    assert_eq!(out.status.code(), Some(26));
    assert_eq!(out.stdout, b"000\n");
    assert_eq!(
        out.stderr,
        &b"curl: cannot open 'missing.txt'\n\
           curl: try 'curl --help' or 'curl --manual' for more information\n\
           curl: (26) Failed to open/read local data from file/application\n"[..]
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn ftp_upload_keeps_to_the_rate() {
    let dir = scratch("ftp-rate");
    let (url, peer) = ftp_peer();
    let start = std::time::Instant::now();
    let target = format!("{url}/x");
    let out = curl(
        &["-sS", "--limit-rate", "42", "-T", "hello.txt", &target],
        &dir,
    );
    // 21 bytes at 42 bytes a second.
    assert!(start.elapsed() >= Duration::from_millis(490));
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(peer.join().unwrap().1, b"hello from the bench\n");
    // The time limit also ends a slow upload.
    let (url, peer) = ftp_peer();
    let target = format!("{url}/x");
    let slow = [
        "-sS",
        "-m",
        "1",
        "--limit-rate",
        "4",
        "-T",
        "hello.txt",
        &target,
    ];
    assert_eq!(curl(&slow, &dir).status.code(), Some(28));
    drop(peer);
    std::fs::remove_dir_all(dir).unwrap();
}

/// An FTP server that accepts a transfer and then sends nothing. It takes a
/// little of an upload now and then if `sips`. It gives up after ten seconds.
fn stalled_ftp_peer(sips: bool) -> String {
    let control = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let data = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let url = format!("ftp://{}/x", control.local_addr().unwrap());
    thread::spawn(move || {
        let (stream, _) = control.accept().unwrap();
        let mut out = &stream;
        out.write_all(b"220 ready.\r\n").unwrap();
        for line in BufReader::new(&stream).lines() {
            let line = line.unwrap();
            let reply = match line.split(' ').next().unwrap() {
                "USER" => "230 Login successful.".to_owned(),
                "PWD" => "257 \"/\" is the current directory.".to_owned(),
                "EPSV" => format!(
                    "229 Entering Extended Passive Mode (|||{}|).",
                    data.local_addr().unwrap().port()
                ),
                "TYPE" => "200 Type set.".to_owned(),
                "SIZE" => "213 5".to_owned(),
                _ => "150 Opening data connection.".to_owned(),
            };
            out.write_all(format!("{reply}\r\n").as_bytes()).unwrap();
            if reply.starts_with("150") {
                break;
            }
        }
        let (mut conn, _) = data.accept().unwrap();
        for _ in 0..100 {
            if sips && conn.read(&mut [0; 1 << 18]).unwrap_or(0) == 0 {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    });
    url
}

#[test]
fn the_time_limit_ends_a_stalled_ftp_transfer() {
    let dir = scratch("ftp-stall");
    // More than the buffers of the sockets hold.
    std::fs::write(dir.join("large"), vec![7; 32 << 20]).unwrap();
    let limited = ["--limit-rate", "100m", "-T", "large"];
    for (sips, args) in [
        (false, &limited[..]),
        (true, &limited),
        (false, &["-T", "large"]),
        (true, &["-T", "large"]),
        (false, &[]),
    ] {
        let url = stalled_ftp_peer(sips);
        let start = std::time::Instant::now();
        let out = curl(&[&["-sS", "-m", "1", &url], args].concat(), &dir);
        assert_eq!(out.status.code(), Some(28), "{sips} {args:?} {out:?}");
        assert!(start.elapsed() < Duration::from_secs(4), "{sips} {args:?}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn http_put_and_method_conflicts() {
    let dir = scratch("http-put");
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let url = format!("http://{}/notes/", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut input = BufReader::new(&stream);
        let mut request = Vec::new();
        let mut length = 0;
        loop {
            let start = request.len();
            input.read_until(b'\n', &mut request).unwrap();
            let line = String::from_utf8_lossy(&request[start..]).to_ascii_lowercase();
            if let Some(v) = line.strip_prefix("content-length:") {
                length = v.trim().parse().unwrap();
            }
            if line == "\r\n" {
                break;
            }
        }
        let mut body = vec![0; length];
        input.read_exact(&mut body).unwrap();
        request.extend(body);
        (&stream)
            .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
            .unwrap();
        request
    });
    let out = curl(
        &["-sS", "-T", "hello.txt", "-w", "%{http_code}\n", &url],
        &dir,
    );
    assert_eq!(out.stdout, b"204\n");
    let request = String::from_utf8(server.join().unwrap()).unwrap();
    assert!(
        request.starts_with("PUT /notes/hello.txt HTTP/1.1\r\n"),
        "{request}"
    );
    assert!(
        request.ends_with("Content-Length: 21\r\n\r\nhello from the bench\n"),
        "{request}"
    );
    assert!(!request.contains("Content-Type"));

    for (extra, method) in [("-d", "POST (-d, --data)"), ("-I", "HEAD (-I, --head)")] {
        let mut args = vec!["-T", "hello.txt", extra];
        if extra == "-d" {
            args.push("x=1");
        }
        args.push(&url);
        let out = curl(&args, &dir);
        assert_eq!(out.status.code(), Some(2));
        assert_eq!(
            String::from_utf8(out.stderr).unwrap(),
            format!(
                "Warning: You can only select one HTTP request method! You asked for both PUT \n\
                 Warning: (-T, --upload-file) and {method}.\n"
            )
        );
        args.insert(0, "-sS");
        assert_eq!(curl(&args, &dir).stderr, b"");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A TFTP server for one request: it sends FILE in one block, or the error
/// File not found, and returns the request.
fn tftp_peer(file: Option<&'static [u8]>) -> (String, thread::JoinHandle<Vec<u8>>) {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let url = format!("tftp://{}", socket.local_addr().unwrap());
    let handle = thread::spawn(move || {
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut buf = [0; 600];
        let (n, client) = socket.recv_from(&mut buf).unwrap();
        let reply = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        reply
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        match file {
            Some(bytes) => {
                reply
                    .send_to(&[&[0, 3, 0, 1][..], bytes].concat(), client)
                    .unwrap();
                let mut ack = [0; 16];
                let (m, _) = reply.recv_from(&mut ack).unwrap();
                assert_eq!(&ack[..m], [0, 4, 0, 1]);
            }
            None => {
                reply
                    .send_to(b"\0\x05\0\x01File not found\0", client)
                    .unwrap();
            }
        }
        buf[..n].to_vec()
    });
    (url, handle)
}

#[test]
fn tftp_reads_and_reports_missing_files() {
    let dir = scratch("tftp");
    let (url, peer) = tftp_peer(Some(b"3\n14\n"));
    let out = curl(
        &[
            "-sS",
            "-w",
            "%{http_code} %{size_download}\n",
            &format!("{url}/data/numbers.txt"),
        ],
        &dir,
    );
    assert_eq!(out.stdout, b"3\n14\n000 5\n");
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(peer
        .join()
        .unwrap()
        .starts_with(b"\0\x01data/numbers.txt\0octet\0"));

    let (url, peer) = tftp_peer(None);
    let out = curl(&["-sS", &format!("{url}/nothing.txt")], &dir);
    assert_eq!(out.status.code(), Some(68));
    assert_eq!(out.stderr, b"curl: (68) TFTP: File Not Found\n");
    peer.join().unwrap();

    let out = curl(&["-sS", "-I", &format!("{url}/readme.txt")], &dir);
    assert_eq!(out.status.code(), Some(8));
    assert_eq!(out.stderr, b"curl: (8) Weird server reply\n");
    std::fs::remove_dir_all(dir).unwrap();
}
