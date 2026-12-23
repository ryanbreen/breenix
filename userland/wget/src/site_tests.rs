//! Whole downloads from loopback sites, one test per reported failure.
use super::{options::size, *};
use std::{
    net::{Ipv4Addr, TcpListener},
    path::PathBuf,
    sync::{Arc, Mutex},
};

/// Each request as its first line and its header fields.
type Log = Arc<Mutex<Vec<(String, String)>>>;

struct Site {
    origin: String,
    log: Log,
}
impl Site {
    /// Serve until the test process ends. The answer gets "GET /path".
    fn new(answer: impl Fn(&str, &str) -> String + Send + 'static) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let origin = listener.local_addr().unwrap().to_string();
        let log = Log::default();
        let seen = log.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut input = BufReader::new(&stream);
                let mut line = String::new();
                input.read_line(&mut line).unwrap();
                let mut fields = String::new();
                while input.read_line(&mut fields).unwrap() > 2 {}
                let line = line.split(" HTTP/").next().unwrap().to_owned();
                let reply = answer(&line, &fields);
                seen.lock().unwrap().push((line, fields));
                // A client that read enough may already be gone.
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        Self { origin, log }
    }
    /// A site of HTML pages. Any other path is missing.
    fn pages(pages: &'static [(&'static str, &'static str)]) -> Self {
        Self::new(|line, _| {
            let path = line.split(' ').nth(1).unwrap();
            match pages.iter().find(|(name, _)| *name == path) {
                Some((_, body)) => html(body),
                None => status("404 Not Found", ""),
            }
        })
    }
    fn dir(&self) -> PathBuf {
        PathBuf::from(&self.origin)
    }
    fn read(&self, name: &str) -> String {
        let path = self.dir().join(name);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }
    fn lines(&self) -> Vec<String> {
        let log = self.log.lock().unwrap();
        log.iter().map(|(line, _)| line.clone()).collect()
    }
    /// The Authorization field of each request, or a dash.
    fn logins(&self) -> Vec<String> {
        let log = self.log.lock().unwrap();
        log.iter()
            .map(|(_, fields)| {
                let field = fields
                    .lines()
                    .find_map(|f| f.strip_prefix("Authorization: "));
                field.unwrap_or("-").to_owned()
            })
            .collect()
    }
}
impl Drop for Site {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.dir());
    }
}
fn status(line: &str, fields: &str) -> String {
    format!("HTTP/1.1 {line}\r\nConnection: close\r\nContent-Length: 0\r\n{fields}\r\n")
}
fn html(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}
/// Run a command line, and return its exit status.
fn wget(args: &[&str]) -> u8 {
    let (opt, urls) = Options::parse(args.iter().map(OsString::from)).unwrap();
    let mut job = Job::new(&opt);
    job.run(urls).unwrap();
    job.status
}

#[test]
fn page_and_directory_share_a_name() {
    for index in [
        "<a href=/p>p</a><a href=/p/one.html>1</a>",
        "<a href=/p/one.html>1</a><a href=/p>p</a>",
    ] {
        let site = Site::new(move |line, _| match line {
            "GET /" => html(index),
            "GET /p" => html("page"),
            "GET /p/one.html" => html("one"),
            _ => status("404 Not Found", ""),
        });
        let url = format!("http://{}/", site.origin);
        // The second run finds the names of the first one.
        for _ in 0..2 {
            assert_eq!(wget(&["-qm", &url]), 0);
            assert_eq!(site.read("p/index.html"), "page");
            assert_eq!(site.read("p/one.html"), "one");
            assert_eq!(std::fs::read_dir(site.dir().join("p")).unwrap().count(), 2);
        }
    }
    // The page, the directory's own index, and a child keep separate files.
    let site = Site::pages(&[
        (
            "/",
            "<a href=/p>p</a><a href=/p/>i</a><a href=/p/one.html>1</a>",
        ),
        ("/p", "page"),
        ("/p/", "index"),
        ("/p/one.html", "one"),
    ]);
    assert_eq!(wget(&["-qr", &format!("http://{}/", site.origin)]), 0);
    assert_eq!(site.read("p/index.html"), "page");
    assert_eq!(site.read("p/index.html.1"), "index");
    assert_eq!(site.read("p/one.html"), "one");
}

#[test]
fn numbered_names_do_not_replace_files() {
    let site = Site::pages(&[
        ("/", "<a href=/p>p</a><a href=/p/>i</a>"),
        (
            "/all",
            "<a href=/p>p</a><a href=/p/index.html.1>1</a><a href=/p/>i</a>",
        ),
        ("/p", "page"),
        ("/p/", "index"),
        ("/p/index.html.1", "one"),
    ]);
    // A file from before the download.
    std::fs::create_dir_all(site.dir().join("p")).unwrap();
    std::fs::write(site.dir().join("p/index.html.1"), "mine").unwrap();
    assert_eq!(wget(&["-qr", &format!("http://{}/", site.origin)]), 0);
    assert_eq!(site.read("p/index.html"), "page");
    assert_eq!(site.read("p/index.html.1"), "mine");
    assert_eq!(site.read("p/index.html.2"), "index");
    // A page of the same download.
    std::fs::remove_dir_all(site.dir()).unwrap();
    assert_eq!(wget(&["-qr", &format!("http://{}/all", site.origin)]), 0);
    assert_eq!(site.read("p/index.html"), "page");
    assert_eq!(site.read("p/index.html.1"), "one");
    assert_eq!(site.read("p/index.html.2"), "index");
}

#[test]
fn only_pages_of_the_walk_make_room_for_a_directory() {
    let pages = &[
        ("/", "<a href=/p/one.html>1</a>"),
        ("/all", "<a href=/p>p</a><a href=/p/one.html>1</a>"),
        ("/p", "page"),
        ("/p/one.html", "one"),
    ];
    let site = Site::pages(pages);
    std::fs::create_dir(site.dir()).unwrap();
    std::fs::write(site.dir().join("p"), "mine").unwrap();
    assert_eq!(wget(&["-qr", &format!("http://{}/", site.origin)]), 3);
    assert_eq!(site.read("p"), "mine");
    // A mirror whose page has gained children since the last run.
    assert_eq!(wget(&["-qr", &format!("http://{}/all", site.origin)]), 0);
    assert_eq!(site.read("p/index.html"), "page");
    assert_eq!(site.read("p/one.html"), "one");
}

fn guarded(challenge: &'static str) -> Site {
    Site::new(move |line, fields| {
        if fields.contains("Authorization: ") {
            html(if line == "GET /d/" {
                "<a href=x>x</a>"
            } else {
                "ok"
            })
        } else {
            status(
                "401 Unauthorized",
                &format!("WWW-Authenticate: {challenge}\r\n"),
            )
        }
    })
}

#[test]
fn login_answers_a_challenge() {
    let site = guarded("Basic realm=\"r\"");
    let out = format!("login-{}", std::process::id());
    let plain = format!("http://{}/a", site.origin);
    let named = format!("http://u:p@{}/a", site.origin);
    let basic = "Basic dTpw";
    assert_eq!(wget(&["-q", "-O", &out, &named]), 0);
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "ok");
    assert_eq!(
        wget(&["-q", "-O", &out, "--user=u", "--password=p", &plain]),
        0
    );
    let http = ["--http-user=u", "--http-password=p"];
    assert_eq!(wget(&["-q", "-O", &out, http[0], http[1], &plain]), 0);
    assert_eq!(site.logins(), ["-", basic, "-", basic, "-", basic]);
    // A request without a full login stays without one.
    assert_eq!(wget(&["-q", "-O", &out, &plain]), 6);
    assert_eq!(wget(&["-q", "-O", &out, "--user=u", &plain]), 6);
    assert_eq!(site.logins()[6..], ["-", "-"]);
    std::fs::remove_file(out).unwrap();

    // One challenge covers the directory, and Digest counts its requests.
    let site = guarded("Digest realm=\"r\", nonce=\"n\", qop=\"auth\"");
    let url = format!("http://u:p@{}/d/", site.origin);
    assert_eq!(wget(&["-qr", &url]), 0);
    assert_eq!(site.read("d/x"), "ok");
    let logins = site.logins();
    let count = |n: &str| logins.iter().filter(|l| l.contains(n)).count();
    assert!(logins[1].starts_with("Digest username=\"u\", realm=\"r\""));
    assert_eq!((count("nc=00000001"), count("nc=00000002")), (2, 1));
}

#[test]
fn login_never_reaches_another_server() {
    let other = guarded("Basic realm=\"r\"");
    let out = format!("other-{}", std::process::id());
    for login in ["", "u:p@"] {
        let target = format!("http://{login}{}/a", other.origin);
        let site = Site::new(move |_, fields| {
            if fields.contains("Authorization: ") {
                status("302 Found", &format!("Location: {target}\r\n"))
            } else {
                status("401 Unauthorized", "WWW-Authenticate: Basic realm=r\r\n")
            }
        });
        let url = format!("http://u:p@{}/a", site.origin);
        assert_ne!(wget(&["-q", "-O", &out, &url]), 0);
        assert_eq!(site.logins(), ["-", "Basic dTpw"]);
    }
    // The first redirect arrived without a login. The second one, which names
    // its own login, was not followed.
    assert_eq!(other.logins(), ["-"]);
    std::fs::remove_file(out).unwrap();
}

#[test]
fn ftp_login_refusal_has_its_own_status() {
    // The replies to USER, PASS, TYPE, and SIZE.
    for (replies, code) in [
        (["331 word", "530 no", "", ""], 6),
        (["530 no", "", "", ""], 6),
        (["331 word", "332 account", "", ""], 6),
        (["331 word", "230 in", "200 ok", "550 missing"], 8),
    ] {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let origin = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut stream = listener.accept().unwrap().0;
            let mut input = BufReader::new(stream.try_clone().unwrap());
            stream.write_all(b"220 ready\r\n").unwrap();
            for reply in replies.iter().filter(|reply| !reply.is_empty()) {
                input.read_line(&mut String::new()).unwrap();
                stream.write_all(format!("{reply}\r\n").as_bytes()).unwrap();
            }
        });
        let url = format!("ftp://{origin}/f");
        let args = ["-q", "--spider", "--user=u", "--password=p", &url];
        assert_eq!(wget(&args), code, "{replies:?}");
        server.join().unwrap();
    }
}

#[test]
fn both_origins_of_a_site_that_moved_to_https() -> Result<()> {
    let mut walk = spider::Walk::new(Url::parse(b"http://a:8080/")?, None);
    let mut links = links::Links::default();
    links.write_all(
        b"<a href=http://a:8080/old><a href=https://a/new><a href=/here>\
          <a href=http://a/port><a href=https://b/host><a href=https://a:444/port>",
    )?;
    links.finish();
    walk.follow(&Url::parse(b"https://a/")?, links, 0, &Options::default())?;
    let queue = walk.queue();
    let paths: Vec<_> = queue.iter().map(|url| url.path()).collect();
    assert_eq!(paths, [b"/".as_slice(), b"/old", b"/new", b"/here"]);
    Ok(())
}

#[test]
fn links_of_a_complete_page_without_a_suffix() {
    const PAGE: &str = "<a href=/next.html>n</a>";
    // RFC 9110 section 9.3.2: a HEAD reply can omit the type.
    for (kind, head, followed) in [
        ("text/html", "typed", true),
        ("text/html", "refused", true),
        ("text/html", "untyped", true),
        ("application/octet-stream", "typed", false),
    ] {
        let site = Site::new(move |line, fields| match line {
            "GET /about" if fields.contains("Range: ") => status(
                "416 Range Not Satisfiable",
                &format!("Content-Range: bytes */{}\r\n", PAGE.len()),
            ),
            "HEAD /about" if head == "refused" => status("405 Method Not Allowed", ""),
            "HEAD /about" if head == "untyped" => status("200 OK", ""),
            "GET /about" | "HEAD /about" => status("200 OK", &format!("Content-Type: {kind}\r\n")),
            "GET /next.html" => html("next"),
            _ => status("404 Not Found", ""),
        });
        std::fs::create_dir(site.dir()).unwrap();
        std::fs::write(site.dir().join("about"), PAGE).unwrap();
        let url = format!("http://{}/about", site.origin);
        assert_eq!(wget(&["-qcr", &url]), 0);
        assert_eq!(site.read("about"), PAGE);
        assert_eq!(
            site.dir().join("next.html").exists(),
            followed,
            "{kind} {head}"
        );
    }
}

#[test]
fn many_links_are_all_queued() -> Result<()> {
    let root = Url::parse(b"http://a/")?;
    let mut walk = spider::Walk::new(root.clone(), None);
    let mut links = links::Links::default();
    // More than 4096 links, and more than 4 MiB of them.
    let long = "x".repeat(1000);
    for i in 0..6000 {
        write!(links, "<a href='{i}{long}'>")?;
    }
    links.finish();
    walk.follow(&root, links, 0, &Options::default())?;
    assert_eq!(walk.queue().len(), 6001);
    Ok(())
}

#[test]
fn level_and_quota() {
    for (spec, bytes) in [
        ("0", Some(0)),
        ("inf", Some(0)),
        ("12", Some(12)),
        ("1.5k", Some(1536)),
        (".5M", Some(1 << 19)),
        ("2g", Some(2 << 30)),
        ("1T", Some(1 << 40)),
        ("99999999t", None),
        ("", None),
        (".", None),
        ("-1", None),
        ("1kb", None),
    ] {
        assert_eq!(size(spec.as_bytes()), bytes, "{spec}");
    }
    let depth = |args: &[&str]| {
        let args = args.iter().chain(&["u"]).map(OsString::from);
        let opt = Options::parse(args).unwrap().0;
        let walk = spider::Walk::new(Url::parse(b"http://a/").unwrap(), None);
        (0..100).find(|depth| !walk.descend(&opt, *depth))
    };
    assert_eq!(depth(&["-r"]), Some(5));
    assert_eq!(depth(&["-rl2"]), Some(2));
    assert_eq!(depth(&["-r", "--level=inf"]), None);
    assert_eq!(depth(&["-m"]), None);
    assert_eq!(depth(&["-m", "-l", "3"]), Some(3));
    assert_eq!(depth(&["-l3", "-m"]), None);
    for bad in ["-lx", "-l-1", "-Q1b"] {
        assert!(Options::parse([bad, "u"].iter().map(OsString::from)).is_err());
    }

    let site = Site::pages(&[
        ("/", "<a href=/a>a</a><a href=/b>b</a>"),
        ("/a", "0123456789"),
        ("/b", "0123456789"),
    ]);
    let url = format!("http://{}/", site.origin);
    // 32 bytes of page and 10 of `a` pass the quota. The file is complete.
    assert_eq!(wget(&["-qr", "-Q41", &url]), 0);
    assert_eq!(site.lines(), ["GET /", "GET /robots.txt", "GET /a"]);
    assert_eq!(site.read("a"), "0123456789");
    // A quota that is reached exactly is not exceeded.
    assert_eq!(wget(&["-qr", "-Q42", &url]), 0);
    assert_eq!(site.lines().last().unwrap(), "GET /b");
}

#[test]
fn a_secret_header_stays_with_its_server() {
    let other = Site::new(|_, _| html("ok"));
    let to = format!("Location: http://{}/\r\n", other.origin);
    let site = Site::new(move |_, _| status("302 Found", &to));
    let out = format!("header-{}", std::process::id());
    let url = format!("http://{}/", site.origin);
    let header = [
        "--header=Authorization: Bearer word",
        "--header=X-Plain: yes",
    ];
    assert_eq!(wget(&["-q", "-O", &out, header[0], header[1], &url]), 0);
    std::fs::remove_file(out).unwrap();
    assert_eq!(site.logins(), ["Bearer word"]);
    assert_eq!(other.logins(), ["-"]);
    assert!(other.log.lock().unwrap()[0].1.contains("X-Plain: yes"));
}

#[test]
fn another_try_continues_or_starts_over() {
    // The first reply ends early.
    for (args, second) in [(&["-qt2"][..], "-"), (&["-qct2"], "Range: bytes=3-")] {
        let turn = std::cell::Cell::new(0);
        let site = Site::new(move |_, fields| {
            turn.set(turn.get() + 1);
            let head = "HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\n";
            match turn.get() {
                1 => format!("{head}abc"),
                _ if fields.contains("Range: bytes=3-") => "HTTP/1.1 206 Partial Content\r\n\
                    Content-Range: bytes 3-5/6\r\nContent-Length: 3\r\n\r\ndef"
                    .into(),
                _ => format!("{head}abcdef"),
            }
        });
        let url = format!("http://{}/file", site.origin);
        let dir = format!("-P{}", site.origin);
        let quick = "--waitretry=0";
        assert_eq!(wget(&[args, &[quick, &dir, &url]].concat()), 0);
        assert_eq!(site.read("file"), "abcdef");
        let log = site.log.lock().unwrap();
        assert_eq!(log.len(), 2);
        assert!(second == "-" || log[1].1.contains(second));
    }
}

#[test]
fn the_log_has_a_line_for_each_file() {
    let site = Site::pages(&[("/a", "12345")]);
    let dir = format!("-P{}", site.origin);
    let log = site.dir().with_extension("log");
    let (a, gone) = (
        format!("http://{}/a", site.origin),
        format!("http://{}/gone", site.origin),
    );
    let args = ["-nv", "-o", log.to_str().unwrap(), &dir, &a, &gone];
    let (mut opt, urls) = Options::parse(args.iter().map(OsString::from)).unwrap();
    opt.open_log().unwrap();
    let mut job = Job::new(&opt);
    job.run(urls).unwrap();
    assert_eq!(job.status, 8);
    let text = std::fs::read_to_string(&log).unwrap();
    std::fs::remove_file(log).unwrap();
    // Every line but the second starts with the date and the time.
    let lines: Vec<&str> = text.lines().collect();
    let saved = format!(" URL:{a} [5/5] -> \"{}/a\" [1]", site.origin);
    assert_eq!(lines[0][19..], saved);
    assert_eq!(lines[1], format!("{gone}:"));
    assert_eq!(&lines[2][19..], " ERROR 404: Not Found.");
}

#[test]
fn a_converted_mirror_stays_current() {
    const DATE: &str = "Last-Modified: Fri, 02 Jan 2026 03:04:05 GMT\r\n";
    const PAGE: &str = "<base href='/d/'><a href=p>p</a><a href=/d/p/one>1</a>\
                        <a href=\"mailto:a@b\">m</a><a href=/gone:x#f>g</a>";
    let site = Site::new(|line, _| {
        let (kind, body) = match line {
            "GET /" => ("text/html", PAGE),
            "GET /d/p" => ("text/html", "page"),
            "GET /d/p/one" => ("text/plain", "one"),
            _ => return status("404 Not Found", ""),
        };
        let length = body.len();
        format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\n{DATE}Content-Length: {length}\r\n\r\n{body}")
    });
    let url = format!("http://{}/", site.origin);
    // The page moved into the directory that took its name.
    let converted = format!(
        "<base href=''><a href=\"d/p/index.html\">p</a><a href=\"d/p/one\">1</a>\
         <a href=\"mailto:a@b\">m</a><a href=\"http://{}/gone:x#f\">g</a>",
        site.origin
    );
    for _ in 0..2 {
        // The missing page gives the run its status.
        assert_eq!(wget(&["-qmkK", &url]), 8);
        assert_eq!(site.read("index.html"), converted);
        assert_eq!(site.read("index.html.orig"), PAGE);
    }
}

#[test]
fn links_of_a_kept_page_are_followed() {
    let site = Site::pages(&[("/", ""), ("/one", "1")]);
    std::fs::create_dir(site.dir()).unwrap();
    std::fs::write(site.dir().join("index.html"), "<a href=one>").unwrap();
    assert_eq!(
        wget(&["-qr", "-nc", &format!("http://{}/", site.origin)]),
        0
    );
    assert_eq!(site.lines(), ["GET /robots.txt", "GET /one"]);
    assert_eq!(site.read("index.html"), "<a href=one>");
}

#[test]
fn links_of_a_kept_page_are_followed_without_directories() {
    let site = Site::pages(&[("/", ""), ("/one", "1")]);
    std::fs::create_dir(site.dir()).unwrap();
    std::fs::write(site.dir().join("index.html"), "<a href=one>").unwrap();
    let dir = format!("-P{}", site.origin);
    let url = format!("http://{}/", site.origin);
    assert_eq!(wget(&["-qr", "-nd", "-nc", &dir, &url]), 0);
    assert_eq!(site.lines(), ["GET /robots.txt", "GET /one"]);
    assert_eq!(site.read("one"), "1");
    assert_eq!(site.read("index.html"), "<a href=one>");
    // A page of this run with the same name is no copy of /a/, so its links
    // do not start from there.
    let site = Site::pages(&[("/", "<a href=a/><a href=b>"), ("/a/", ""), ("/b", "b")]);
    let dir = format!("-P{}", site.origin);
    let url = format!("http://{}/", site.origin);
    assert_eq!(wget(&["-qr", "-nd", "-nc", &dir, &url]), 0);
    assert_eq!(site.lines(), ["GET /", "GET /robots.txt", "GET /b"]);
}

#[test]
fn a_kept_page_needs_no_suffix() {
    let page = "<a href=/one>1</a>";
    for (name, requests) in [
        ("index.html?lang=en", &["GET /robots.txt", "GET /one"][..]),
        // The name does not say what these hold, so the server does.
        ("about", &["HEAD /about", "GET /robots.txt", "GET /one"]),
        (
            "show?file=a.css",
            &["HEAD /show?file=a.css", "GET /robots.txt", "GET /one"],
        ),
        ("notes", &["HEAD /notes"]),
    ] {
        let site = Site::new(move |line, _| match line {
            "HEAD /notes" => status("200 OK", "Content-Type: text/plain\r\n"),
            "GET /one" => html("1"),
            _ if line.starts_with("HEAD ") => status("200 OK", "Content-Type: text/html\r\n"),
            _ => status("404 Not Found", ""),
        });
        std::fs::create_dir(site.dir()).unwrap();
        std::fs::write(site.dir().join(name), page).unwrap();
        let dir = format!("-P{}", site.origin);
        let url = format!("http://{}/{name}", site.origin);
        assert_eq!(wget(&["-qr", "-nd", "-nc", &dir, &url]), 0, "{name}");
        assert_eq!(site.lines(), requests, "{name}");
        assert_eq!(site.dir().join("one").exists(), name != "notes", "{name}");
        assert_eq!(site.read(name), page);
    }
}

#[test]
fn links_of_a_kept_page_start_from_where_its_url_leads() {
    const PAGE: &str = "<a href=one>1</a>";
    for (flat, head) in [(true, true), (true, false), (false, true)] {
        let site = Site::new(move |line, _| match line {
            "GET /docs" | "HEAD /docs" => status("301 Moved Permanently", "Location: /docs/\r\n"),
            "HEAD /docs/" if head => status("200 OK", "Content-Type: text/html\r\n"),
            "HEAD /docs/" => status("405 Method Not Allowed", ""),
            "GET /docs/" => html(PAGE),
            "GET /docs/one" => html("1"),
            _ => status("404 Not Found", ""),
        });
        let dir = format!("-P{}", site.origin);
        let url = format!("http://{}/docs", site.origin);
        let (args, page, one) = if flat {
            (&["-qr", "-nd", "-nc", &dir][..], "docs", "one")
        } else {
            (&["-qr", "-nc"][..], "docs/index.html", "docs/one")
        };
        let args = [args, &[&url]].concat();
        assert_eq!(wget(&args), 0);
        std::fs::remove_file(site.dir().join(one)).unwrap();
        let first = site.lines().len();
        assert_eq!(wget(&args), 0, "{flat} {head}");
        let mut lines = vec!["HEAD /docs", "HEAD /docs/"];
        if !head {
            lines.extend(["GET /docs", "GET /docs/"]);
        }
        lines.extend(["GET /robots.txt", "GET /docs/one"]);
        assert_eq!(site.lines()[first..], lines);
        assert_eq!(site.read(one), "1");
        assert_eq!(site.read(page), PAGE);
    }
}

#[test]
fn a_kept_page_that_the_server_lost_is_a_server_error() {
    const PAGE: &str = "<a href=/one>1</a>";
    for name in ["docs", "docs/index.html"] {
        let site = Site::new(|line, _| match line {
            "HEAD /docs" | "GET /docs" => status("302 Found", "Location: /gone\r\n"),
            _ => status("404 Not Found", ""),
        });
        let page = site.dir().join(name);
        std::fs::create_dir_all(page.parent().unwrap()).unwrap();
        std::fs::write(page, PAGE).unwrap();
        let log = site.dir().join("log");
        let log = format!("-o{}", log.display());
        let dir = format!("-P{}", site.origin);
        let flat = if name == "docs" { "-nd" } else { "-nH" };
        let url = format!("http://{}/docs", site.origin);
        let args = ["-nv", &log, "-r", "-nc", flat, &dir, &url];
        let (mut opt, urls) = Options::parse(args.iter().map(OsString::from)).unwrap();
        opt.open_log().unwrap();
        let mut job = Job::new(&opt);
        job.run(urls).unwrap();
        assert_eq!(job.status, 8, "{name}");
        let lines = ["HEAD /docs", "HEAD /gone", "GET /docs", "GET /gone"];
        assert_eq!(site.lines(), lines, "{name}");
        // The report names the URL that failed, as for a download.
        let log = site.read("log");
        assert!(log.contains(&format!("http://{}/gone:\n", site.origin)));
        assert!(log.contains("ERROR 404: Not Found."), "{log}");
        assert_eq!(site.read(name), PAGE);
    }
}

#[test]
fn the_type_lookup_keeps_the_redirect_limit() {
    // Each path leads to one that is longer.
    let site = Site::new(|line, _| {
        let path = line.split(' ').nth(1).unwrap();
        status("302 Found", &format!("Location: {path}x\r\n"))
    });
    std::fs::create_dir(site.dir()).unwrap();
    std::fs::write(site.dir().join("a"), "<a href=one>").unwrap();
    let dir = format!("-P{}", site.origin);
    let url = format!("http://{}/a", site.origin);
    let args = ["-qr", "-nd", "-nc", "--max-redirect=1", &dir, &url];
    assert_eq!(wget(&args), 8);
    assert_eq!(site.lines(), ["HEAD /a", "HEAD /ax", "GET /a", "GET /ax"]);
}

#[test]
fn a_reply_types_the_page_that_its_name_keeps() {
    let site = Site::new(|line, _| match line {
        "GET /get" => {
            let fields =
                "Content-Type: text/html\r\nContent-Disposition: attachment; filename=page";
            status("200 OK", &format!("{fields}\r\n"))
        }
        "GET /one" => html("1"),
        _ => status("404 Not Found", ""),
    });
    std::fs::create_dir(site.dir()).unwrap();
    std::fs::write(site.dir().join("page"), "<a href=/one>").unwrap();
    let dir = format!("-P{}", site.origin);
    let url = format!("http://{}/get", site.origin);
    let args = ["-qr", "-nd", "-nc", "--content-disposition", &dir, &url];
    assert_eq!(wget(&args), 0);
    assert_eq!(site.lines(), ["GET /get", "GET /robots.txt", "GET /one"]);
}

#[test]
fn another_try_replaces_no_kept_file() {
    // The type lookup fails once, after the reply that names the kept file.
    const PAGE: &str = "<a href=/one>1</a>";
    for option in ["-nH", "-nd", "-c"] {
        let gets = std::cell::Cell::new(0);
        let site = Site::new(move |line, fields| match line {
            "GET /get" => {
                gets.set(gets.get() + 1);
                let given = "Content-Disposition: attachment; filename=docs\r\n";
                match gets.get() {
                    2 => status("503 Service Unavailable", ""),
                    3 if fields.contains("Range: ") => {
                        status("416 Range Not Satisfiable", "Content-Range: bytes */7\r\n")
                    }
                    3 => {
                        let kind = "Content-Type: text/html\r\nContent-Length: 7";
                        format!("HTTP/1.1 200 OK\r\n{given}{kind}\r\n\r\nchanged")
                    }
                    _ => format!("HTTP/1.1 200 OK\r\n{given}Content-Length: 7\r\n\r\nchanged"),
                }
            }
            "GET /one" => html("1"),
            _ => status("404 Not Found", ""),
        });
        std::fs::create_dir(site.dir()).unwrap();
        std::fs::write(site.dir().join("docs"), PAGE).unwrap();
        let dir = format!("-P{}", site.origin);
        let url = format!("http://{}/get", site.origin);
        let retry = ["-t2", "--waitretry=0", "--retry-on-http-error=503"];
        let args = [
            &["-qr", "-nc", "-nH", option, "--content-disposition"][..],
            &retry,
            &[&dir, &url],
        ]
        .concat();
        let code = wget(&args);
        assert_eq!(site.read("docs"), PAGE, "{option}");
        assert_eq!(code, 0, "{option}");
        let lines = "GET /get, HEAD /get, GET /get, GET /get, GET /robots.txt, GET /one";
        assert_eq!(site.lines().join(", "), lines, "{option}");
    }
}

#[test]
fn a_redirect_replaces_no_kept_file() {
    // Without its first directory, /docs/ has the name of the site's index.
    let site = Site::new(|line, _| match line {
        "GET /docs" => status("301 Moved Permanently", "Location: /docs/\r\n"),
        "GET /docs/" => html("changed"),
        _ => status("404 Not Found", ""),
    });
    std::fs::create_dir(site.dir()).unwrap();
    std::fs::write(site.dir().join("index.html"), "mine").unwrap();
    let dir = format!("-P{}", site.origin);
    let url = format!("http://{}/docs", site.origin);
    let args = ["-qr", "-nc", "-nH", "--cut-dirs=1", &dir, &url];
    assert_eq!(wget(&args), 0);
    assert_eq!(site.read("index.html"), "mine");
}

#[test]
fn another_try_finishes_its_own_file() {
    // The first reply ends early, so the file is not one that -nc keeps.
    let gets = std::cell::Cell::new(0);
    let site = Site::new(move |line, _| match line {
        "GET /docs" => status("301 Moved Permanently", "Location: /docs/\r\n"),
        "GET /docs/" => {
            gets.set(gets.get() + 1);
            let page = html("complete");
            let end = if gets.get() == 1 { 4 } else { 0 };
            page[..page.len() - end].to_owned()
        }
        _ => status("404 Not Found", ""),
    });
    let url = format!("http://{}/docs", site.origin);
    let args = ["-qr", "-nc", "-t2", "--waitretry=0", &url];
    assert_eq!(wget(&args), 0);
    assert_eq!(site.read("docs/index.html"), "complete");
}

#[test]
fn a_file_kept_from_ftp_has_no_links() {
    let site = Site::pages(&[]);
    std::fs::create_dir(site.dir()).unwrap();
    let dir = format!("-P{}", site.origin);
    for name in ["about", "page.html"] {
        std::fs::write(site.dir().join(name), "<a href=one>").unwrap();
        let url = format!("ftp://{}/{name}", site.origin);
        let args = ["-qr", "-nd", "-nc", "-T2", &dir, &url];
        assert_eq!(wget(&args), 0, "{name}");
    }
    assert!(site.lines().is_empty());
}

#[test]
fn a_reply_to_the_head_method_has_no_body() {
    let site = Site::new(|line, _| match line {
        "HEAD /old" => status("302 Found", "Location: /new\r\n"),
        "HEAD /new" => {
            let fields = "Content-Encoding: gzip\r\nContent-Length: 5";
            format!("HTTP/1.1 200 OK\r\n{fields}\r\n\r\n")
        }
        _ => status("404 Not Found", ""),
    });
    let dir = format!("-P{}", site.origin);
    let url = format!("http://{}/old", site.origin);
    for option in ["--compression=none", "--compression=gzip"] {
        assert_eq!(wget(&["-q", "--method=head", option, &dir, &url]), 0);
        assert_eq!(site.read("old"), "");
    }
}

#[test]
fn page_requisites_are_not_examples_in_text() {
    let site = Site::pages(&[
        (
            "/",
            "<code>src=\"demo.png\"</code><script>s = 'src=\"no.js\"'</script>\
             <img title='src=no.gif' alt=\"src='no\" name='src=' src=a.png><p style='background:url(b.png)'>",
        ),
        ("/a.png", "a"),
        ("/b.png", "b"),
    ]);
    assert_eq!(wget(&["-qp", &format!("http://{}/", site.origin)]), 0);
    let lines = ["GET /", "GET /robots.txt", "GET /a.png", "GET /b.png"];
    assert_eq!(site.lines(), lines);
}

#[test]
fn a_page_read_for_links_replaces_no_file() {
    let site = Site::pages(&[("/", "<a href=x.pdf>"), ("/x.pdf", "pdf")]);
    std::fs::create_dir(site.dir()).unwrap();
    let page = site.dir().join("index.html");
    std::fs::write(&page, "mine").unwrap();
    std::fs::set_permissions(page, std::os::unix::fs::PermissionsExt::from_mode(0o444)).unwrap();
    let url = format!("http://{}/", site.origin);
    for args in ["-qrApdf", "-qrcApdf", "-qmApdf"] {
        assert_eq!(wget(&[args, &url]), 0);
        assert_eq!(site.read("index.html"), "mine");
        assert_eq!(site.read("x.pdf"), "pdf");
    }
}

#[test]
fn a_partial_file_grows_only_under_its_own_name() {
    let site = Site::new(|line, fields| {
        if line == "GET /old" {
            return status("302 Found", "Location: /new\r\n");
        }
        let given = "Content-Disposition: attachment; filename=new\r\n";
        if fields.contains("Range: bytes=2-") {
            return format!(
                "HTTP/1.1 206 Partial Content\r\n{given}Content-Range: bytes 2-5/6\r\n\
                 Content-Length: 4\r\n\r\n2345"
            );
        }
        format!("HTTP/1.1 200 OK\r\n{given}Content-Length: 6\r\n\r\n012345")
    });
    std::fs::create_dir(site.dir()).unwrap();
    let dir = format!("-P{}", site.origin);
    for (option, path) in [
        ("--content-disposition", "get"),
        ("--trust-server-names", "old"),
    ] {
        std::fs::write(site.dir().join(path), "ab").unwrap();
        let url = format!("http://{}/{path}", site.origin);
        assert_eq!(wget(&["-qc", option, &dir, &url]), 0);
        assert_eq!(site.read(path), "ab");
        assert_eq!(site.read("new"), "012345");
        std::fs::remove_file(site.dir().join("new")).unwrap();
    }
}

#[test]
fn conversion_leaves_scripts_and_text_alone() {
    const PAGE: &str = "<script>i.src = a; new URL(b); s = 'href=\"c\"'</script>use src=c \
                        <img onclick='x.src = y; new URL(z)' title = \"1 < 2 > 0\" alt='\"' src=";
    let site = Site::pages(&[(
        "/p.html",
        "<script>i.src = a; new URL(b); s = 'href=\"c\"'</script>use src=c \
         <img onclick='x.src = y; new URL(z)' title = \"1 < 2 > 0\" alt='\"' src=d>",
    )]);
    let dir = format!("-P{}", site.origin);
    let origin = format!("http://{}", site.origin);
    assert_eq!(wget(&["-qk", &dir, &format!("{origin}/p.html")]), 0);
    assert_eq!(site.read("p.html"), format!("{PAGE}\"{origin}/d\">"));
}

#[test]
fn names_for_accept_and_directories() {
    let root = Url::parse(b"http://www.a.test/").unwrap();
    let queued = |args: &[&str], link: &str| {
        let args = [&["-r"], args, &["u"]].concat();
        let opt = Options::parse(args.iter().map(OsString::from)).unwrap().0;
        let mut walk = spider::Walk::new(root.clone(), None);
        let link = link.as_bytes();
        walk.enqueue(&root.clone().into(), link, 0, &opt).unwrap();
        walk.queue().len() == 2
    };
    for (args, link, wanted) in [
        (&["-A.png"][..], "/x.png?v=1", true),
        (&["-A.png"], "/x?v=1.png", false),
        (&["-A.png"], "/x.html", true),
        (&["-A.png", "-l1"], "/x.html", false),
        (&["-R*.p?g"], "/x.png", false),
        (&["-I", "/a/b"], "/a/b/c/x", true),
        (&["-Ia/b"], "/a/bc/x", false),
        (&["-X", "/a/*"], "/a/b/x", false),
        (&["-X", "/a/*"], "/a/b/c/x", true),
        (&["-L"], "/x", false),
        (&["-L"], "x", true),
        (&[], "http://b.test/", false),
        (&["-H"], "http://b.test/", true),
        (&["-H"], "ftp://b.test/", false),
        (&["-HDa.test"], "http://b.a.test/", true),
        (&["-HDa.test"], "http://ba.test/", false),
        (&["-H", "--exclude-domains=b.test"], "http://b.test/", false),
    ] {
        assert_eq!(queued(args, link), wanted, "{args:?} {link}");
    }
}

#[test]
fn robots_rules_of_another_host() {
    let other = Site::new(|line, _| match line {
        "GET /robots.txt" => html("User-agent: *\nDisallow: /private\n"),
        _ => html("ok"),
    });
    let page = format!(
        "<a href=http://{0}/private>p</a><a href=http://{0}/open>o</a>",
        other.origin
    );
    let site = Site::new(move |line, _| match line {
        "GET /" => html(&page),
        _ => status("404 Not Found", ""),
    });
    assert_eq!(wget(&["-qrH", &format!("http://{}/", site.origin)]), 0);
    assert_eq!(other.lines(), ["GET /robots.txt", "GET /open"]);
}
