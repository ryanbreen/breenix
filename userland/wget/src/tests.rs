use super::*;
fn no_login(url: &Url) -> auth::Auth {
    auth::Auth::new(url.clone(), None)
}
fn scan(walk: &mut spider::Walk, base: &Url, page: &[u8]) -> Result<()> {
    let mut links = links::Links::default();
    links.write_all(page)?;
    links.finish();
    walk.follow(base, links, 0, &Options::default())
}
#[test]
fn existing_downloads() -> Result<()> {
    use std::net::{Ipv4Addr, TcpListener};
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let base = Url::parse(format!("http://{}/index.html", listener.local_addr()?).as_bytes())?;
    let worker = std::thread::spawn(move || -> Result<()> {
        for response in [
            b"HTTP/1.1 304 Not Modified\r\n\r\n".as_slice(),
            b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 3-5/6\r\nTransfer-Encoding: chunked\r\n\r\n4\r\ndefx\r\n0\r\n\r\n"
        ]{
            let (mut stream,_)=listener.accept()?;
            stream.set_read_timeout(Some(Duration::from_secs(3)))?;
            let mut lines=BufReader::new((&stream).take(4096));
            let mut line=Vec::new();
            loop{
                line.clear();
                if lines.read_until(10,&mut line)?<=2{break}
            }
            stream.write_all(response)?;
        }
        Ok(())
    });
    let name = OsString::from(format!("wget-index-{}.html", std::process::id()));
    let mut f = File::create_new(&name)?;
    f.write_all(b"<a href='child'>link</a>")?;
    let mut target = Target {
        parent: None,
        name: name.clone(),
        file: Some(f),
        modified: Some(SystemTime::now()),
        offset: 0,
        written: false,
        nested: false,
    };
    let mut walk = spider::Walk::new(base.clone(), None);
    walk.robots = Some(Vec::new());
    let opt = Options {
        recursive: true,
        timestamp: true,
        ..Default::default()
    };
    let mut job = Job {
        opt: &opt,
        output: None,
        status: 0,
        received: 0,
    };
    let unchanged = web::get(&mut job, &base, &mut target, &mut walk, 0);
    target.file.as_ref().unwrap().set_len(3)?;
    target.offset = 3;
    let partial = web::get(&mut job, &base, &mut target, &mut walk, 0);
    worker.join().unwrap()?;
    let length = target.file.unwrap().metadata()?.len();
    std::fs::remove_file(name)?;
    unchanged?;
    assert!(walk.queue().iter().any(|url| url.path() == b"/child"));
    assert!(partial.is_err() && length <= 6);
    Ok(())
}
#[test]
fn resolve_and_confine_paths() {
    let base = Url::parse(b"https://a/dir/index?q").unwrap();
    let child = base.resolve(b"x/../raw%FF#link").unwrap();
    assert_eq!(child.target, b"/dir/raw%FF");
    assert_eq!(child.filename().unwrap(), b"raw\xff");
    assert!(!base.allows(&base.resolve(b"../out").unwrap(), true));
    assert!(!base.allows(&base.resolve(b"//b/dir/file").unwrap(), true));
    assert!(base.resolve(b"%2e%2e").unwrap().filename().is_err());
    assert!(base.resolve(b"a%2fb").unwrap().filename().is_err());
}
#[test]
fn timestamps() {
    let d = b"Sun, 06 Nov 1994 08:49:37 GMT";
    let t = http_date(d).unwrap();
    assert_eq!(t.duration_since(UNIX_EPOCH).unwrap().as_secs(), 784111777);
    assert_eq!(format_date(t).unwrap().as_bytes(), d);
}
#[test]
fn wrong_resume() {
    assert_eq!(range(b"bytes 3-5/6", 3).unwrap(), 3);
    for bad in [b"bytes 2-5/6".as_slice(), b"bytes 3-4/6", b"bytes 3-9/6"] {
        assert!(range(bad, 3).is_err());
    }
}

fn peer(responses: Vec<Vec<u8>>) -> Result<Url> {
    use std::net::{Ipv4Addr, TcpListener};
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let url = Url::parse(format!("http://{}/index.html", listener.local_addr()?).as_bytes())?;
    std::thread::spawn(move || -> Result<()> {
        for response in responses {
            let (mut stream, _) = listener.accept()?;
            stream.set_read_timeout(Some(Duration::from_secs(3)))?;
            let mut reader = BufReader::new(&stream);
            let mut line = Vec::new();
            while reader.read_until(10, &mut line)? > 2 {
                line.clear();
            }
            stream.write_all(&response)?;
        }
        Ok(())
    });
    Ok(url)
}

#[test]
fn large_mirror() -> Result<()> {
    let mut page = b"<a href='child'>".to_vec();
    page.resize(5 * 1024 * 1024, b' ');
    let url = peer(vec![[
        b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n".as_slice(),
        &page,
    ]
    .concat()])?;
    let opt = Options {
        recursive: true,
        mirror: true,
        timestamp: true,
        ..Default::default()
    };
    let mut walk = spider::Walk::new(url.clone(), None);
    walk.robots = Some(vec![]);
    let name = OsString::from(format!("large-{}.html", std::process::id()));
    let mut file = File::create_new(&name)?;
    file.write_all(b"previous")?;
    let mut target = Target {
        parent: None,
        name: name.clone(),
        file: Some(file),
        modified: Some(UNIX_EPOCH),
        offset: 0,
        written: false,
        nested: false,
    };
    let result = web::get(
        &mut Job {
            opt: &opt,
            output: None,
            status: 0,
            received: 0,
        },
        &url,
        &mut target,
        &mut walk,
        0,
    );
    let saved = std::fs::read(&name)?;
    std::fs::remove_file(name)?;
    result?;
    assert!(saved == page);
    assert!(walk.queue().iter().any(|u| u.path() == b"/child"));
    Ok(())
}

#[test]
fn upgrade_root() -> Result<()> {
    let root = Url::parse(b"http://a/")?;
    let mut walk = spider::Walk::new(root, None);
    let base = Url::parse(b"https://a/")?;
    scan(&mut walk, &base, b"<a href='page'>")?;
    assert!(walk
        .queue()
        .iter()
        .any(|url| url.path() == b"/page" && url.scheme == Scheme::Https));
    Ok(())
}

#[test]
fn resume_complete() -> Result<()> {
    let url = peer(vec![
        b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */16\r\n\r\n".to_vec(),
    ])?;
    let opt = Options {
        recursive: true,
        resume: true,
        ..Default::default()
    };
    let mut walk = spider::Walk::new(url.clone(), None);
    walk.robots = Some(vec![]);
    let name = OsString::from(format!("resume-{}.html", std::process::id()));
    let mut file = File::create_new(&name)?;
    file.write_all(b"<a href='child'>")?;
    let mut target = Target {
        parent: None,
        name: name.clone(),
        file: Some(file),
        modified: None,
        offset: 16,
        written: false,
        nested: false,
    };
    let result = web::get(
        &mut Job {
            opt: &opt,
            output: None,
            status: 0,
            received: 0,
        },
        &url,
        &mut target,
        &mut walk,
        0,
    );
    std::fs::remove_file(name)?;
    result?;
    assert!(walk.queue().iter().any(|url| url.path() == b"/child"));
    Ok(())
}

#[test]
fn robots_redirect() -> Result<()> {
    let url = peer(vec![
        b"HTTP/1.1 302 Found\r\nLocation: /rules\r\n\r\n".to_vec(),
        b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabc".to_vec(),
    ])?;
    assert_eq!(
        web::robots(&url, &Options::default(), &mut no_login(&url))?,
        b"abc"
    );
    Ok(())
}
#[test]
fn robots_specific() -> Result<()> {
    let url = Url::parse(b"https://a/")?;
    let mut walk = spider::Walk::new(url.clone(), None);
    walk.robots =
        Some(b"User-agent: *\nDisallow: /\nUser-agent: Wget\nDisallow: /private\n".to_vec());
    for link in [b"public".as_slice(), b"private"] {
        walk.enqueue(&url.clone().into(), link, 0, &Options::default())?;
    }
    assert_eq!(walk.queue().len(), 2);
    assert_eq!(walk.queue().last().unwrap().path(), b"/public");
    Ok(())
}

#[test]
fn document_base() -> Result<()> {
    let url = Url::parse(b"https://a/")?;
    let mut walk = spider::Walk::new(url.clone(), None);
    scan(&mut walk, &url, b"<base href='/sub/'><a href='x.html'>")?;
    assert_eq!(walk.queue().len(), 2);
    assert_eq!(walk.queue().last().unwrap().path(), b"/sub/x.html");
    Ok(())
}

#[test]
fn option_spellings() -> Result<()> {
    let (opts, _) = Options::parse(
        ["-rnp", "--no-check-cert", "--out=file", "url"]
            .into_iter()
            .map(OsString::from),
    )?;
    assert!(opts.recursive && opts.no_parent && opts.insecure);
    assert_eq!(opts.output.as_deref(), Some(OsStr::new("file")));
    assert!(Options::parse(["--no", "url"].into_iter().map(OsString::from)).is_err());
    Ok(())
}

#[test]
fn directory_redirect() -> Result<()> {
    let url = peer(vec![
        b"HTTP/1.1 301 Moved\r\nLocation: /docs/\r\n\r\n".to_vec(),
        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\npage".to_vec(),
    ])?
    .resolve(b"/docs")?;
    let dir = Path::new(OsStr::from_bytes(&url.authority));
    std::fs::create_dir(dir)?;
    let opt = Options {
        recursive: true,
        ..Default::default()
    };
    let mut walk = spider::Walk::new(url.clone(), None);
    let mut target = Target::new(&opt, &url, &mut walk)?;
    let result = web::get(
        &mut Job {
            opt: &opt,
            output: None,
            status: 0,
            received: 0,
        },
        &url,
        &mut target,
        &mut walk,
        0,
    );
    let saved = std::fs::read(dir.join("docs/index.html"));
    let child = Target::new(&opt, &url.resolve(b"/docs/one.html")?, &mut walk);
    let again = Target::new(&opt, &url, &mut walk);
    std::fs::remove_dir_all(dir)?;
    result?;
    assert_eq!(saved?, b"page");
    child?;
    again?;
    Ok(())
}
/// Read one request from a test peer: the head, and a body of the length
/// it gives.
fn take_request(stream: &std::net::TcpStream) -> Result<Vec<u8>> {
    let mut input = BufReader::new(stream.take(65536));
    let mut request = Vec::new();
    let mut length = 0;
    loop {
        let start = request.len();
        if input.read_until(10, &mut request)? == 0 {
            return Ok(request);
        }
        let line = request[start..].to_ascii_lowercase();
        if let Some(value) = line.strip_prefix(b"content-length:") {
            length = std::str::from_utf8(value.trim_ascii())
                .unwrap()
                .parse()
                .unwrap();
        }
        if line == b"\r\n" {
            break;
        }
    }
    let mut body = vec![0; length];
    input.read_exact(&mut body)?;
    request.extend(body);
    Ok(request)
}
// --post-data sends a POST with the data (#4342). A 303 changes the method
// to GET, as the wget manual describes.
#[test]
fn post_data_and_see_other() -> Result<()> {
    use std::net::{Ipv4Addr, TcpListener};
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let url = format!("http://{}/notes", listener.local_addr()?);
    let worker = std::thread::spawn(move || -> Result<Vec<Vec<u8>>> {
        let mut seen = Vec::new();
        for reply in [
            b"HTTP/1.1 303 See Other\r\nLocation: /notes/7\r\nContent-Length: 0\r\n\r\n".as_slice(),
            b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nstored",
        ] {
            let (mut stream, _) = listener.accept()?;
            stream.set_read_timeout(Some(Duration::from_secs(5)))?;
            seen.push(take_request(&stream)?);
            stream.write_all(reply)?;
        }
        Ok(seen)
    });
    let name = std::env::temp_dir().join(format!("wget-post-{}.json", std::process::id()));
    let (opt, urls) = Options::parse(
        [
            OsString::from("-q"),
            "--post-data".into(),
            "title=b\u{e9}ans".into(),
            "-O".into(),
            name.clone().into(),
            url.into(),
        ]
        .into_iter(),
    )?;
    let mut job = Job {
        opt: &opt,
        output: None,
        status: 0,
        received: 0,
    };
    job.run(urls)?;
    let seen = worker.join().unwrap()?;
    let saved = std::fs::read(&name)?;
    std::fs::remove_file(&name)?;
    assert_eq!(job.status, 0);
    assert_eq!(saved, b"stored");
    assert!(seen[0].starts_with(b"POST /notes HTTP/1.1\r\n"));
    assert!(seen[0].ends_with(
        b"Content-Type: application/x-www-form-urlencoded\r\nContent-Length: 12\r\n\r\ntitle=b\xc3\xa9ans"
    ));
    assert!(seen[1].starts_with(b"GET /notes/7 HTTP/1.1\r\n"));
    assert!(seen[1].ends_with(b"\r\n\r\n"));
    Ok(())
}
#[test]
fn post_data_and_post_file_conflict() {
    let words = |list: &[&str]| list.iter().map(OsString::from).collect::<Vec<_>>();
    let (opt, _) =
        Options::parse(words(&["--post-data=x", "--post-file", "f", "u"]).into_iter()).unwrap();
    assert_eq!(
        opt.conflict(),
        Some("You cannot specify both --post-data and --post-file.")
    );
    let (opt, _) = Options::parse(words(&["--post-f=f", "u"]).into_iter()).unwrap();
    assert_eq!(opt.post_file.as_deref(), Some(OsStr::new("f")));
    assert_eq!(opt.conflict(), None);
}
