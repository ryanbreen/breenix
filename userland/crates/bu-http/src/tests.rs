use super::Response;

// wget's --post-data and --post-file (#4342): the body follows a form
// type and its length, and a GET keeps its fields.
#[test]
fn post_carries_the_body() {
    let mut wire = Vec::new();
    super::post(
        &mut wire,
        b"h:80",
        b"/notes",
        Some(b"Basic eA=="),
        b"title=\xffbeans",
    )
    .unwrap();
    assert_eq!(
        wire,
        &b"POST /notes HTTP/1.1\r\nHost: h:80\r\nUser-Agent: Wget\r\nAccept: */*\r\n\
           Accept-Encoding: identity\r\nConnection: close\r\nAuthorization: Basic eA==\r\n\
           Content-Type: application/x-www-form-urlencoded\r\nContent-Length: 12\r\n\r\n\
           title=\xffbeans"[..]
    );
    let mut get = Vec::new();
    super::request(&mut get, b"h", b"/", false, 3, None, None).unwrap();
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
