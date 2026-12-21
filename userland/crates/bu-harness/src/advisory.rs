//! Hostile HTTP replies for the cve- cases of wget. tests/outside/cve.py has
//! the cases. The peer expects the listed requests in order, each on its own connection.
use super::{check, download::fields};
use std::{
    io::{self, Write},
    net::{TcpListener, TcpStream},
};

struct Exchange {
    path: &'static [u8],
    /// The client must send no field with this lowercase name.
    absent: &'static [u8],
    reply: &'static [u8],
}
fn exchange(path: &'static [u8], reply: &'static [u8]) -> Exchange {
    Exchange {
        path,
        absent: b"authorization:",
        reply,
    }
}
const BODY: &[u8] = b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 5\r\n\r\nbody\n";

fn exchanges(port: u16) -> Vec<Exchange> {
    match port {
        49421 => vec![
            exchange(b"/note", b"HTTP/1.1 302 Found\r\nLocation: /.wgetrc\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"),
            exchange(b"/.wgetrc", BODY),
        ],
        49422 => vec![
            exchange(b"/note", b"HTTP/1.1 302 Found\r\nLocation: /..%2Foutside%2Fvictim\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"),
            exchange(b"/..%2Foutside%2Fvictim", BODY),
        ],
        49423 => vec![
            exchange(b"/note", b"HTTP/1.1 302 Found\r\nLocation: /next\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n-1000\r\nbody\r\n0\r\n\r\n"),
            exchange(b"/next", BODY),
        ],
        49424 => vec![exchange(b"/note", b"HTTP/1.1 200 OK\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n-1000\r\nbody\r\n0\r\n\r\n")],
        49425 => vec![
            exchange(b"/note", b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"r\"\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"),
            Exchange {
                path: b"/note",
                absent: b"location:",
                reply: b"HTTP/1.1 302 Found\r\nLocation: http://localhost:49425/next\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
            },
            exchange(b"/next", BODY),
        ],
        49426 => vec![exchange(b"/note", b"HTTP/1.1 302 Found\r\nLocation: ftp://localhost/.profile\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")],
        49429 | 49430 => vec![exchange(b"/note", BODY)],
        49427 => vec![exchange(b"/note", b"HTTP/1.1 200 OK\r\nX-Note: \x1b[2K\x1b[1A\r\nConnection: close\r\nContent-Length: 5\r\n\r\nbody\n")],
        _ => vec![Exchange {
            path: b"/a%20HTTP/1.1%0D%0AX-Added:%20b",
            absent: b"x-added:",
            reply: BODY,
        }],
    }
}

pub(super) fn serve(stream: TcpStream, listener: TcpListener, port: u16) -> io::Result<()> {
    let mut next = Some(stream);
    for step in exchanges(port) {
        let mut stream = match next.take() {
            Some(stream) => stream,
            None => listener.accept()?.0,
        };
        let sent = fields(&stream, b"GET", step.path)?.to_ascii_lowercase();
        check(
            !sent
                .split(|b| *b == 10)
                .any(|row| row.starts_with(step.absent)),
        )?;
        stream.write_all(step.reply)?;
    }
    Ok(())
}
