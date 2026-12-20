//! Whole downloads from loopback sites, one test per reported failure.
use super::*;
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
    let mut job = Job {
        opt: &opt,
        output: None,
        status: 0,
        received: 0,
    };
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
