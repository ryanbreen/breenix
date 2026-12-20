use std::{
    ffi::OsStr,
    fs,
    io::{BufRead, BufReader, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    os::unix::ffi::OsStrExt,
    path::PathBuf,
    process::{Command, Output},
};

const REDIRECT: &[u8] = b"HTTP/1.1 302 Found\r\nLocation: /first\r\nContent-Length: 0\r\n\r\n";
const FIRST: &[u8] = b"HTTP/1.1 200 OK\r\nX-Path: first\r\nContent-Length: 1\r\n\r\n";
const SECOND: &[u8] = b"HTTP/1.1 200 OK\r\nX-Path: second\r\nContent-Length: 1\r\n\r\n";
const KEEP: &[u8] = b"K\0\xffP";

fn serve(listener: TcpListener) {
    for socket in listener.incoming() {
        let mut stream = socket.unwrap();
        let mut input = BufReader::new(&stream);
        let mut line = String::new();
        if input.read_line(&mut line).unwrap() == 0 {
            return; // The test closes the fixture with an empty connection.
        }
        let path = line.split_whitespace().nth(1).unwrap().to_owned();
        let mut range = false;
        loop {
            line.clear();
            assert_ne!(input.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            range |= line.eq_ignore_ascii_case("Range: bytes=4-\r\n");
        }
        let response = match path.as_str() {
            "/start" => REDIRECT.to_vec(),
            "/loop" => b"HTTP/1.1 302 Found\r\nLocation: /loop\r\nContent-Length: 0\r\n\r\n".to_vec(),
            "/first" => [FIRST, b"A"].concat(),
            "/second" => [SECOND, b"B"].concat(),
            "/bad" => b"HTTP/1.1 302 Found\r\nLocation: /missing\r\nContent-Length: 0\r\n\r\n".to_vec(),
            "/missing" => b"HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\n\r\ngone".to_vec(),
            "/complete" if range => b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */4\r\nContent-Length: 4\r\n\r\ndone".to_vec(),
            "/short" if range => b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */3\r\nContent-Length: 0\r\n\r\n".to_vec(),
            "/resume" if range => b"HTTP/1.1 302 Found\r\nLocation: /tail\r\nContent-Length: 0\r\n\r\n".to_vec(),
            "/tail" if range => b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 4-5/6\r\nContent-Length: 2\r\n\r\nab".to_vec(),
            _ => panic!("unexpected request for {path} with range={range}"),
        };
        stream.write_all(&response).unwrap();
    }
}

struct Dir(PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn fixture(test: impl FnOnce(&std::path::Path, &str, &mut Command) -> Output) -> (Dir, Output) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let path = std::env::temp_dir().join(format!("curl-{}-{}", std::process::id(), addr.port()));
    fs::create_dir(&path).unwrap();
    let dir = Dir(path);
    let server = std::thread::spawn(move || serve(listener));
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_curl"));
    cmd.current_dir(&dir.0).args(["-s", "-m", "5"]);
    let out = test(&dir.0, &format!("http://{addr}"), &mut cmd);
    drop(TcpStream::connect(addr).unwrap());
    server.join().unwrap();
    (dir, out)
}

#[test]
fn mixed_urls_keep_output_order() {
    // APFS rejects non-UTF-8 names. Exercise the same pairing on a
    // multibyte path there and the raw byte path on Linux and Breenix.
    #[cfg(target_os = "macos")]
    let file = OsStr::from_bytes(b"out-\xc3\xbf");
    #[cfg(not(target_os = "macos"))]
    let file = OsStr::from_bytes(b"out-\xff");
    let (dir, out) = fixture(|dir, base, cmd| {
        fs::write(dir.join("second"), KEEP).unwrap();
        cmd.arg("--url")
            .arg(format!("{base}/first"))
            .arg("-O")
            .arg(format!("{base}/second"))
            .arg("-o")
            .arg(file)
            .arg(format!("--url={base}/first"))
            .output()
            .unwrap()
    });
    assert!(out.status.success());
    assert_eq!(fs::read(dir.0.join("second")).unwrap(), KEEP);
    assert_eq!(fs::read(dir.0.join("first")).unwrap(), b"A");
    assert_eq!(fs::read(dir.0.join(file)).unwrap(), b"B");
    assert_eq!(out.stdout, b"A");
}

fn failed_redirect(args: &[&str], name: &str) {
    let (dir, out) = fixture(|dir, base, cmd| {
        fs::write(dir.join(name), KEEP).unwrap();
        cmd.arg("-fL")
            .args(args)
            .arg(format!("{base}/bad"))
            .output()
            .unwrap()
    });
    assert_eq!(out.status.code(), Some(22));
    assert!(out.stdout.is_empty());
    assert_eq!(fs::read(dir.0.join(name)).unwrap(), KEEP);
}

#[test]
fn failed_explicit_output() {
    failed_redirect(&["-o", "out"], "out");
}
#[test]
fn failed_remote_name() {
    failed_redirect(&["-O"], "bad");
}
#[test]
fn failed_resume() {
    failed_redirect(&["-C", "-", "-o", "out"], "out");
}
#[test]
fn created_parents_limit_access() {
    use std::os::unix::fs::PermissionsExt;

    let (dir, out) = fixture(|_, base, cmd| {
        cmd.args(["--create-dirs", "-o", "one/two/out"])
            .arg(format!("{base}/first"))
            .output()
            .unwrap()
    });
    assert!(out.status.success());
    for parent in ["one", "one/two"] {
        let mode = fs::metadata(dir.0.join(parent))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o027, 0, "{parent} mode {mode:o}");
    }
}

#[test]
fn failed_create_dirs() {
    let (dir, out) = fixture(|_, base, cmd| {
        cmd.args(["-fL", "--create-dirs", "-o", "new/out"])
            .arg(format!("{base}/bad"))
            .output()
            .unwrap()
    });
    assert_eq!(out.status.code(), Some(22));
    assert!(out.stdout.is_empty());
    assert!(!dir.0.join("new").exists());
}

#[test]
fn resume_requires_matching_total_for_416() {
    for (name, flags, code) in [
        ("complete", "-O", 0),
        ("complete", "-fO", 0),
        ("short", "-O", 33),
        ("short", "-fO", 22),
    ] {
        let (dir, out) = fixture(|dir, base, cmd| {
            fs::write(dir.join(name), KEEP).unwrap();
            cmd.args([flags, "-C", "-"])
                .arg(format!("{base}/{name}"))
                .output()
                .unwrap()
        });
        assert_eq!(out.status.code(), Some(code), "{flags} {name}");
        assert_eq!(fs::read(dir.0.join(name)).unwrap(), KEEP);
    }
}

#[test]
fn resume_across_redirect() {
    let (dir, out) = fixture(|dir, base, cmd| {
        fs::write(dir.join("resume"), KEEP).unwrap();
        cmd.args(["-fLO", "-C", "-"])
            .arg(format!("{base}/resume"))
            .output()
            .unwrap()
    });
    assert!(out.status.success());
    assert_eq!(fs::read(dir.0.join("resume")).unwrap(), b"K\0\xffPab");
}

#[test]
fn refused_range_preserves_destination() {
    let (dir, out) = fixture(|dir, base, cmd| {
        fs::write(dir.join("out"), KEEP).unwrap();
        cmd.args(["-fL", "-C", "-", "-o", "out"])
            .arg(format!("{base}/start"))
            .output()
            .unwrap()
    });
    assert_eq!(out.status.code(), Some(33));
    assert_eq!(fs::read(dir.0.join("out")).unwrap(), KEEP);
}

#[test]
fn header_dump_spans_redirects_and_urls() {
    let (dir, out) = fixture(|dir, base, cmd| {
        fs::write(dir.join("headers"), KEEP).unwrap();
        cmd.args(["-L", "-D", "headers"])
            .arg(format!("{base}/start"))
            .arg(format!("{base}/second"))
            .output()
            .unwrap()
    });
    assert!(out.status.success());
    assert_eq!(out.stdout, b"AB");
    assert_eq!(
        fs::read(dir.0.join("headers")).unwrap(),
        [REDIRECT, FIRST, SECOND].concat()
    );
}

#[test]
fn redirect_headers_survive_limit_on_stdout() {
    let block = b"HTTP/1.1 302 Found\r\nLocation: /loop\r\nContent-Length: 0\r\n\r\n";
    for flag in ["-IL", "-iL"] {
        let (_dir, out) = fixture(|_, base, cmd| {
            cmd.args([flag, "--max-redirs", "1"])
                .arg(format!("{base}/loop"))
                .output()
                .unwrap()
        });
        assert_eq!(out.status.code(), Some(47));
        assert_eq!(out.stdout, block.repeat(2));
    }
}

#[test]
fn include_headers_on_success() {
    let (dir, out) = fixture(|_, base, cmd| {
        cmd.args(["-ifL", "--create-dirs", "-o", "new/out"])
            .arg(format!("{base}/start"))
            .output()
            .unwrap()
    });
    assert!(out.status.success());
    assert_eq!(
        fs::read(dir.0.join("new/out")).unwrap(),
        [REDIRECT, FIRST, b"A"].concat()
    );
}
