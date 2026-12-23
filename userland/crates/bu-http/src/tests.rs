use super::Response;

// wget's --post-data and --post-file (#4342): the body follows a form
// type and its length, and a GET keeps its fields.
#[test]
fn post_carries_the_body() {
    let mut wire = Vec::new();
    let mut post = super::Request::new(b"POST", b"h:80", b"/notes").unwrap();
    post.set(b"Authorization", b"Basic eA==").unwrap();
    post.send(&mut wire, Some(b"title=\xffbeans")).unwrap();
    assert_eq!(
        wire,
        &b"POST /notes HTTP/1.1\r\nHost: h:80\r\nUser-Agent: Wget\r\nAccept: */*\r\n\
           Accept-Encoding: identity\r\nConnection: close\r\nAuthorization: Basic eA==\r\n\
           Content-Type: application/x-www-form-urlencoded\r\nContent-Length: 12\r\n\r\n\
           title=\xffbeans"[..]
    );
    let mut get = Vec::new();
    let mut request = super::Request::new(b"GET", b"h", b"/").unwrap();
    request.set(b"Range", b"bytes=3-").unwrap();
    request.send(&mut get, None).unwrap();
    assert_eq!(
        get,
        &b"GET / HTTP/1.1\r\nHost: h\r\nUser-Agent: Wget\r\nAccept: */*\r\n\
           Accept-Encoding: identity\r\nConnection: close\r\nRange: bytes=3-\r\n\r\n"[..]
    );
}

#[test]
fn boundaries() {
    let mut wire=b"HTTP/1.1 103 Early Hints\r\n\r\nHTTP/1.1 200 OK\r\ntRAnsFer-EncoDing: Chunked\r\n\r\n2;foo=bar\r\n\xff\0\r\n0\r\nX-Test: x\r\n\r\nnext".as_slice();
    let head = Response::read(&mut wire, false, io::sink()).unwrap();
    let mut body = Vec::new();
    head.copy_body(&mut wire, &mut body).unwrap();
    assert_eq!(body, b"\xff\0");
    assert_eq!(wire, b"next");
}
use std::io;

#[test]
fn incomplete_or_conflicting_framing() {
    for bytes in [
        b"Content-Length: 3\r\n\r\n12".as_slice(),
        b"Content-Length: 0\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
        b"Content-Length: 0\r\nContent-Length: 2\r\n\r\n",
        b"Transfer-Encoding: chunked\r\n\r\n2\r\nok\r\n",
    ] {
        let wire = [b"HTTP/1.1 200 OK\r\n".as_slice(), bytes].concat();
        let mut stream = wire.as_slice();
        assert!(Response::read(&mut stream, false, io::sink())
            .and_then(|r| r.copy_body(&mut stream, io::sink()))
            .is_err());
    }
}

#[test]
fn requests_reject_added_lines() {
    use super::Request;
    assert!(Request::new(b"GET", b"h", b"/a b").is_err());
    assert!(Request::new(b"GET /x", b"h", b"/").is_err());
    let mut request = Request::new(b"GET", b"h", b"/").unwrap();
    assert!(request.set(b"X", b"1\r\nY: 2").is_err());
    assert!(request.set(b"X: 1\r\nY", b"2").is_err());
}

#[test]
fn content_codings() {
    let mut packed = Vec::new();
    let plain = b"plain text, plain text, plain text\n";
    for (name, format) in [
        ("gzip", bu_flate::Format::Gzip),
        ("deflate", bu_flate::Format::Zlib),
        ("Deflate", bu_flate::Format::Raw),
    ] {
        packed.clear();
        bu_flate::encode(&mut &plain[..], &mut packed, format, 6, None, 0).unwrap();
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Encoding: {name}\r\nContent-Length: {}\r\n\r\n",
            packed.len()
        );
        let wire = [head.as_bytes(), &packed].concat();
        let decode = |mut wire: &[u8]| {
            let mut out = Vec::new();
            let reply = Response::read(&mut wire, false, io::sink())?;
            reply.copy_decoded(&mut wire, &mut out).map(|n| (n, out))
        };
        assert_eq!(
            decode(&wire).unwrap(),
            (packed.len() as u64, plain.to_vec()),
            "{name}"
        );
        assert!(decode(&wire[..wire.len() - 1]).is_err(), "{name}");
    }
}

#[test]
fn disposition_names_one_file() {
    for (field, name) in [
        ("attachment; filename=\"a b.txt\"", Some("a b.txt")),
        (
            "attachment; name=\"x;filename=y\"; FileName=c.txt ; z=1",
            Some("c.txt"),
        ),
        ("inline; filename=\"../../etc/passwd\"", Some("passwd")),
        ("attachment; filename=\"C:\\dir\\q\\\"t\"", Some("q\"t")),
        ("attachment; filename=\"..\"", None),
        ("attachment; filename=\"open", None),
        ("attachment", None),
    ] {
        let wire = format!("HTTP/1.1 200 OK\r\nContent-Disposition: {field}\r\n\r\n");
        let reply = Response::read(&mut wire.as_bytes(), false, io::sink()).unwrap();
        assert_eq!(
            reply.disposition().as_deref(),
            name.map(str::as_bytes),
            "{field}"
        );
    }
}
