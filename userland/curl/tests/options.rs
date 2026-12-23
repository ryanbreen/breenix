//! What the suite's cases cannot show: requests that must not carry a secret,
//! files that must stay as they are, and output that has a time in it.
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener},
    path::PathBuf,
    process::{Command, Output},
    sync::{Arc, Mutex},
};

/// A server that keeps each request's header, and a directory to run in.
struct Site {
    addr: SocketAddr,
    seen: Arc<Mutex<Vec<String>>>,
    dir: PathBuf,
}
impl Site {
    fn new(answer: impl Fn(&str) -> String + Send + 'static) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::<Mutex<Vec<String>>>::default();
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut input = BufReader::new(&stream);
                let mut head = String::new();
                while !head.ends_with("\r\n\r\n") {
                    assert_ne!(input.read_line(&mut head).unwrap(), 0);
                }
                let reply = answer(&head);
                log.lock().unwrap().push(head);
                // A client that read enough may already be gone.
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        let name = format!("curl-options-{}-{}", std::process::id(), addr.port());
        let dir = std::env::temp_dir().join(name);
        fs::create_dir(&dir).unwrap();
        Self { addr, seen, dir }
    }
    fn curl(&self, args: &[&str]) -> Output {
        self.with(&[], args)
    }
    fn with(&self, env: &[(&str, &str)], args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_curl"))
            .env_clear()
            .envs(env.iter().copied())
            .current_dir(&self.dir)
            .args(["-m", "5"])
            .args(args)
            .output()
            .unwrap()
    }
    fn requests(&self) -> Vec<String> {
        std::mem::take(&mut self.seen.lock().unwrap())
    }
    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }
}
impl Drop for Site {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}
fn reply(status: &str, fields: &str, body: &str) -> String {
    let length = body.len();
    format!("HTTP/1.1 {status}\r\n{fields}Content-Length: {length}\r\n\r\n{body}")
}

#[test]
fn a_redirect_takes_no_secret_to_another_server() {
    let other = Site::new(|_| reply("200 OK", "", "ok"));
    let to = format!("Location: {}\r\n", other.url("/"));
    let site = Site::new(move |_| reply("302 Found", &to, ""));
    let secrets = ["-sL", "--oauth2-bearer", "word", "-b", "a=b"];
    let url = site.url("/");
    let secret = |head: &str| (head.contains("Bearer word"), head.contains("Cookie: a=b"));
    assert!(site
        .curl(&[&secrets[..], &[&url]].concat())
        .status
        .success());
    assert_eq!(secret(&site.requests()[0]), (true, true));
    assert_eq!(secret(&other.requests()[0]), (false, false));
    let trusted = [&secrets[..], &["--location-trusted", &url]].concat();
    assert!(site.curl(&trusted).status.success());
    assert_eq!(secret(&other.requests()[0]), (true, true));
    // --proto limits redirects too.
    let out = site.curl(&["-sSL", "--proto-redir", "=https", &url]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        "curl: (1) Protocol \"http\" disabled (in redirect)\n"
    );
    assert!(other.requests().is_empty());
}

#[test]
fn an_upload_survives_a_redirect_but_a_post_does_not() {
    let site = Site::new(|head| match head.split(' ').nth(1) {
        Some("/found") => reply("302 Found", "Location: /end\r\n", ""),
        Some("/other") => reply("303 See Other", "Location: /end\r\n", ""),
        _ => reply("200 OK", "", ""),
    });
    fs::write(site.dir.join("up"), "").unwrap();
    for (args, path, verb) in [
        (["-T", "up"], "/found", "PUT "),
        (["-T", "up"], "/other", "GET "),
        (["-d", ""], "/found", "GET "),
    ] {
        assert!(site
            .curl(&["-sL", args[0], args[1], &site.url(path)])
            .status
            .success());
        assert!(site.requests()[1].starts_with(verb), "{args:?} {path}");
    }
}

#[test]
fn proxies_from_the_environment() {
    let proxy = Site::new(|head| {
        if head.starts_with("CONNECT") {
            reply("407 Proxy Authentication Required", "", "")
        } else {
            reply("200 OK", "", "ok")
        }
    });
    let address = format!("http://u:p@{}", proxy.addr);
    let run = |name: &str, args: &[&str]| {
        let out = proxy.with(&[(name, &address)], &[&["-sS"], args].concat());
        (out.status.code(), proxy.requests())
    };
    let (code, seen) = run("http_proxy", &["http://example.test:80/a"]);
    assert_eq!(code, Some(0));
    assert!(seen[0].starts_with("GET http://example.test/a HTTP/1.1\r\n"));
    assert!(seen[0].contains("\r\nProxy-Authorization: Basic dTpw\r\n"));
    // The server's login stays out of what the proxy reads for https.
    let (code, seen) = run(
        "HTTPS_PROXY",
        &["-u", "me:secret", "https://example.test/a"],
    );
    assert_eq!(code, Some(56));
    assert!(seen[0].starts_with("CONNECT example.test:443 HTTP/1.1\r\n"));
    assert!(!seen[0].contains("\r\nAuthorization"));
    let direct = "http://127.0.0.1:1/";
    for (name, args) in [
        ("HTTP_PROXY", &[direct][..]),
        ("http_proxy", &["--noproxy", "127.0.0.0/8", direct]),
    ] {
        assert_eq!(run(name, args), (Some(7), Vec::new()), "{name}");
    }
}

#[test]
fn files_that_stay() {
    let site = Site::new(|head| {
        if head.contains("If-Modified-Since") {
            return reply("304 Not Modified", "", "");
        }
        reply(
            "200 OK",
            "Content-Disposition: attachment; filename=../got\r\n",
            "new",
        )
    });
    let got = site.dir.join("got");
    fs::write(&got, "old").unwrap();
    let out = site.curl(&["-s", "-z", "got", "-o", "got", &site.url("/a")]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(fs::read_to_string(&got).unwrap(), "old");
    // The server's name loses its directory, and does not replace a file.
    let named = ["-s", "-O", "-J", &site.url("/a")];
    assert_eq!(site.curl(&named).status.code(), Some(23));
    assert_eq!(fs::read_to_string(&got).unwrap(), "old");
    fs::remove_file(&got).unwrap();
    assert_eq!(site.curl(&named).status.code(), Some(0));
    assert_eq!(fs::read_to_string(&got).unwrap(), "new");
    assert_eq!(fs::read_dir(&site.dir).unwrap().count(), 1);
}

#[test]
fn a_failed_time_condition_keeps_the_file() {
    for body in ["", "changed"] {
        let site = Site::new(move |head| {
            assert!(head.contains("If-Unmodified-Since: "));
            reply("412 Precondition Failed", "", body)
        });
        let cache = site.dir.join("cache");
        fs::write(&cache, "old").unwrap();
        for (args, code) in [(&[][..], 0), (&["-f"], 22), (&["--fail-with-body"], 22)] {
            let common = ["-s", "-z", "-cache", "-o", "cache", &site.url("/")];
            let out = site.curl(&[args, &common].concat());
            assert_eq!(out.status.code(), Some(code), "{args:?}");
            assert_eq!(fs::read_to_string(&cache).unwrap(), "old", "{args:?}");
        }
    }
    // Without a leading dash the 412 answers some other condition.
    let site = Site::new(|_| reply("412 Precondition Failed", "", "why"));
    let out = site.curl(&[
        "-s",
        "-z",
        "1 Jan 2026",
        "-H",
        "If-Match: x",
        &site.url("/"),
    ]);
    assert_eq!(out.stdout, b"why");
}

#[test]
fn retries_wait_and_end() {
    let site = Site::new(|_| reply("503 Busy", "Retry-After: 1\r\n", ""));
    let out = site.curl(&["--retry", "1", "-f", &site.url("/")]);
    assert_eq!(out.status.code(), Some(22));
    let failed = "curl: (22) The requested URL returned error: 503\n";
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        format!(
            "{failed}Warning: Problem : HTTP error. Will retry in 1 second. 1 retry left.\n{failed}"
        )
    );
    assert_eq!(site.requests().len(), 2);
    // A refused connection counts only on request, and time runs out.
    let closed = "http://127.0.0.1:1/";
    let refused = |args: &[&str]| {
        let out = site.curl(&[&["--retry", "1", "--retry-delay", "2"], args, &[closed]].concat());
        assert_eq!(out.status.code(), Some(7));
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("Will retry")
    };
    assert!(!refused(&[]));
    assert!(!refused(&["--retry-connrefused", "--retry-max-time", "1"]));
    assert!(refused(&["--retry-connrefused"]));
}

#[test]
fn another_try_takes_back_what_the_last_one_wrote() {
    // The first reply to each request stops after two bytes.
    let cut = std::cell::Cell::new(false);
    let site = Site::new(move |head| {
        let start = if head.contains("Range: bytes=2-") {
            2
        } else {
            0
        };
        let status = ["200 OK", "206 Partial Content"][start / 2];
        cut.set(!cut.get());
        // A failed reply need not name the file that the next one does.
        let name = ["name", "filename"][usize::from(!cut.get() || head.contains(" /a "))];
        let fields = format!(
            "Content-Disposition: attachment; {name}=got\r\nContent-Range: bytes {start}-5/6\r\n"
        );
        let mut whole = reply(status, &fields, &"012345"[start..]);
        if cut.get() {
            whole.truncate(whole.len() - (4 - start));
        }
        whole
    });
    let got = site.dir.join("got");
    for (before, args, path) in [
        (Some("01"), &["-C", "2", "-o", "got"][..], "/a"),
        (Some("01"), &["-C", "-", "-o", "got"], "/a"),
        (None, &["-OJ"], "/a"),
        (None, &["-OJ"], "/got"),
    ] {
        let _ = fs::remove_file(&got);
        if let Some(text) = before {
            fs::write(&got, text).unwrap();
        }
        let again = ["-s", "--retry", "1", "--retry-all-errors"];
        let out = site.curl(&[&again, args, &[&site.url(path)]].concat());
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        assert_eq!(fs::read_to_string(&got).unwrap(), "012345", "{args:?}");
        assert_eq!(site.requests().len(), 2);
    }
}

#[test]
fn a_file_of_options_can_name_another() {
    let site = Site::new(|_| reply("200 OK", "", "ok"));
    let write = |name: &str, text: &str| fs::write(site.dir.join(name), text).unwrap();
    write("one", "config = two\n");
    write("two", &format!("silent\nurl = {}\n", site.url("/")));
    let out = site.curl(&["-K", "one"]);
    assert_eq!((out.status.code(), &out.stdout[..]), (Some(0), &b"ok"[..]));
    // A value for a flag, an unknown name, and a file that names itself.
    for text in ["silent = 1\n", "nonsense\n", "config = bad\n"] {
        write("bad", text);
        let out = site.curl(&["-K", "bad", &site.url("/")]);
        assert_eq!(out.status.code(), Some(26), "{text}");
    }
}
