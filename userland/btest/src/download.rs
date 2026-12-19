//! Wget peers. Require each request before returning the corresponding data.
use super::{check, TIME};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
};

fn request(stream: &TcpStream, verb: &[u8], path: &[u8]) -> io::Result<Vec<u8>> {
    stream.set_read_timeout(Some(TIME))?;
    stream.set_write_timeout(Some(TIME))?;
    let mut input = BufReader::new(stream).take(8192);
    let mut line = Vec::new();
    input.read_until(10, &mut line)?;
    check(line.starts_with(&[verb, b" ", path, b" HTTP/1."].concat()))?;
    let mut fields = Vec::new();
    loop {
        let n = input.read_until(10, &mut fields)?;
        check(n >= 2 && fields.ends_with(b"\r\n"))?;
        if n == 2 {
            return Ok(fields.to_ascii_lowercase());
        }
    }
}

pub(super) fn serve(mut stream: TcpStream, listener: TcpListener, port: u16) -> io::Result<()> {
    match port {
        49406 => {
            let headers = request(&stream, b"GET", b"/part")?;
            check(
                headers
                    .split(|b| *b == 10)
                    .any(|field| field.starts_with(b"if-modified-since: ")),
            )?;
            stream.write_all(b"HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n")
        }
        49407 => binary(stream),
        49401 => {
            request(&stream, b"GET", b"/bytes")?;
            stream.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n\0\xff\r\n1\r\nx\r\n0\r\n\r\n")
        }
        49402 => {
            request(&stream, b"HEAD", b"/gone")?;
            stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
        }
        49403 => {
            let fields = request(&stream, b"GET", b"/part")?;
            check(
                fields
                    .split(|b| *b == 10)
                    .any(|line| line == b"range: bytes=3-\r"),
            )?;
            stream.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Length: 3\r\nContent-Range: bytes 3-5/6\r\n\r\ndef")
        }
        _ => {
            request(&stream, b"GET", b"/dir/")?;
            let html = b"<a href='item'>file</a><a href='../out'>parent</a>";
            write!(stream,"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n",html.len())?;
            stream.write_all(html)?;
            drop(stream);
            let (mut robots, _) = listener.accept()?;
            request(&robots, b"GET", b"/robots.txt")?;
            robots.write_all(
                b"HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
            )?;
            drop(robots);
            let (mut item, _) = listener.accept()?;
            request(&item, b"GET", b"/dir/item")?;
            item.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 2\r\n\r\nok")
        }
    }
}

fn binary(stream: TcpStream) -> io::Result<()> {
    use std::net::Ipv4Addr;
    let mut input = BufReader::new(stream);
    input.get_mut().write_all(b"220 Ready\r\n")?;
    let mut logged_in = false;
    let mut binary = false;
    let mut data = None;
    for _ in 0..16 {
        let mut line = Vec::new();
        input.by_ref().take(4096).read_until(10, &mut line)?;
        let out = input.get_mut();
        match line.as_slice() {
            b"USER anonymous\r\n" => {
                logged_in = true;
                out.write_all(b"230 Welcome\r\n")?
            }
            b"SYST\r\n" => out.write_all(b"215 UNIX Type: L8\r\n")?,
            b"PWD\r\n" => out.write_all(b"257 \"/\"\r\n")?,
            b"TYPE I\r\n" => {
                binary = true;
                out.write_all(b"200 OK\r\n")?
            }
            b"SIZE raw\r\n" => out.write_all(b"213 4\r\n")?,
            b"MDTM raw\r\n" => out.write_all(b"500 Unsupported\r\n")?,
            b"PASV\r\n" | b"EPSV\r\n" => {
                let p = 49408u16;
                data = Some(TcpListener::bind((Ipv4Addr::LOCALHOST, p))?);
                if line.starts_with(b"EPSV") {
                    write!(out, "229 Passive (|||{p}|)\r\n")?
                } else {
                    let ip = Ipv4Addr::LOCALHOST.to_string().replace('.', ",");
                    write!(out, "227 Passive ({ip},{},{})\r\n", p / 256, p % 256)?
                }
            }
            b"RETR raw\r\n" if logged_in && binary => {
                let listener = data.ok_or_else(|| io::Error::other("missing data connection"))?;
                listener.set_nonblocking(true)?;
                let (mut payload, _) = listener.accept()?;
                out.write_all(b"150 Opening\r\n")?;
                payload.write_all(b"\xff\r\n\0")?;
                drop(payload);
                return out.write_all(b"226 Sent\r\n");
            }
            _ => return Err(io::Error::other("unexpected FTP command")),
        }
    }
    Err(io::Error::other("missing FTP download"))
}
