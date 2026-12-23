//! The scripted peers of the network client suites, one per case. The parent
//! binds before launching the client. Replies stay on loopback.
mod advisory;
mod clients;
mod download;
#[path = "../../../ntpd/suite/peer.rs"]
mod ntp;
mod site;
mod submission;
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener, UdpSocket},
    thread::{self, JoinHandle},
    time::Duration,
};
const TIME: Duration = Duration::from_secs(4);
/// A port with no listener, for refused-connection cases.
const CLOSED: u16 = 49380;
fn check(ok: bool) -> io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(io::Error::other("loopback exchange mismatch"))
    }
}
pub fn port(program: &str, id: &str) -> Option<u16> {
    Some(match (program, id) {
        ("dig", "mx") => 49351,
        ("dig", "reverse") => 49352,
        ("dig", "trace") => 49385,
        ("host", "mail") => 49353,
        ("nslookup", "mail") => 49354,
        ("nc", "stream") => 49355,
        ("nc", "datagram") => 49356,
        ("rdate", "clock" | "silent") => 49357,
        ("tftp", "download") => 49358,
        ("tftp", "upload") => 49359,
        ("telnet", "escape") => 49360,
        ("ss", "bound" | "all" | "state") => 49361,
        // A bound socket gives fuser and lsof a holder in each of the three harnesses:
        // the peer driver in the reference container, btest, and breplay.
        ("fuser", "closed-stdout") => 49431,
        ("lsof", "bound") => 49432,
        ("ftp", "files") => 49363,
        ("ftp", "verbose") => 49364,
        ("ftp", "prompt") => 49365,
        ("ftp", "remove" | "remove-verbose") => 49451,
        ("tftp", "missing") => 49452,
        ("telnet", "end-of-input") => 49453,
        ("telnet", "hangup") => 49454,
        ("sendmail", "headers") => 49366,
        ("sendmail", "keep") => 49367,
        ("sendmail", "stop") => 49368,
        ("ntpd", "clock" | "panic" | "ignored" | "minsane" | "foreground") => 49369,
        ("wget", "chunk") => 49401,
        ("wget", "spider") => 49402,
        ("wget", "resume") => 49403,
        ("wget", "mirror") => 49404,
        ("wget", "secure") => 49405,
        ("wget", "fresh") => 49406,
        ("wget", "binary") => 49407,
        // 49408 carries the data of the FTP download.
        ("wget", "digest") => 49409,
        ("wget", "retry") => 49410,
        ("wget", "cve-2010-2252-redirect-name") => 49421,
        ("wget", "cve-2004-1487-redirect-parent") => 49422,
        ("wget", "cve-2017-13089-redirect-chunk") => 49423,
        ("wget", "cve-2017-13090-negative-chunk") => 49424,
        ("wget", "cve-2021-31879-redirect-login") => 49425,
        ("wget", "cve-2016-4971-redirect-ftp") => 49426,
        ("wget", "cve-2004-1488-header-escape") => 49427,
        ("wget", "cve-2025-60876-target-bytes") => 49428,
        ("wget", "cve-2024-38428-login-semicolon") => 49429,
        ("wget", "cve-2024-10524-short-form") => 49430,
        ("curl", "chunk") => 49401,
        ("curl", "head") => 49402,
        ("curl", "secure") => 49405,
        ("curl", "digest") => 49409,
        ("curl", "post") => 49411,
        ("curl", "redirect" | "netrc") => 49412,
        ("whois", "lookup") => 49413,
        ("whois", "local") => 49415,
        ("curl", "fail" | "fail-shown") => 49414,
        ("curl", "found") => 49401,
        ("curl", "authority") => 49405,
        ("curl", "names") => 49418,
        ("wget", "authority") => 49405,
        ("wget", "recursive") => 49404,
        ("wget", "spider-found") => 49386,
        ("nc", "zero") => 49387,
        // The option cases of curl and wget share one small site each.
        (
            "curl",
            "form" | "query" | "data" | "json" | "upload" | "logins" | "limits" | "any-login"
            | "bearer" | "error-body" | "headers" | "part" | "rest" | "config" | "startup" | "jar"
            | "jar-sent" | "proxy" | "connect-to" | "trusted" | "since" | "retry" | "into"
            | "literal",
        ) => 49416,
        (
            "wget",
            "http-login" | "early-login" | "post-data" | "post-file" | "put-file" | "patch-data"
            | "quota" | "level" | "accept" | "reject" | "include" | "span" | "offline"
            | "offline-site" | "keep" | "given-name" | "last-name" | "log" | "retry-busy" | "slow"
            | "cookies" | "cookies-sent" | "packed",
        ) => 49417,
        // start() binds no socket for CLOSED, so these cases see a refusal.
        ("whois" | "telnet" | "rdate", "refused") => CLOSED,
        _ => return None,
    })
}
pub struct Peer {
    worker: Option<JoinHandle<io::Result<()>>>,
    listener: Option<TcpListener>,
    bound: Option<UdpSocket>,
}
impl Peer {
    pub fn start(program: &str, id: &str) -> io::Result<Self> {
        let mut p = Self {
            worker: None,
            listener: None,
            bound: None,
        };
        let Some(port) = port(program, id).filter(|&p| p != CLOSED) else {
            return Ok(p);
        };
        let addr = (Ipv4Addr::LOCALHOST, port);
        if matches!(port, 49355 | 49357 | 49360 | 49363..=49368 | 49386 | 49387 | 49401..=49407 | 49409..=49418 | 49421..=49430 | 49451 | 49453 | 49454)
        {
            let listener = TcpListener::bind(addr)?;
            p.listener = Some(listener.try_clone()?);
            p.worker = Some(thread::spawn(move || {
                let (mut stream, source) = listener.accept()?;
                stream.set_read_timeout(Some(TIME))?;
                stream.set_write_timeout(Some(TIME))?;
                match port {
                    49415 => {
                        let mut query = [0; 11];
                        stream.read_exact(&mut query)?;
                        check(&query == b"-r object\r\n")?;
                        stream.write_all(b"key: local\r\n")
                    }
                    49413 => {
                        let mut query = [0; 8];
                        stream.read_exact(&mut query)?;
                        check(&query == b"object\r\n")?;
                        stream.write_all(b"key: one\r\nkey: two\r\n")
                    }
                    49401..=49404 | 49406..=49407 | 49409 | 49411..=49412 | 49414 | 49418 => {
                        download::serve(stream, listener, port)
                    }
                    49421..=49430 => advisory::serve(stream, listener, port),
                    49416 | 49417 => site::serve(stream, listener, port),
                    49386 => clients::spider(stream, listener),
                    49387 => clients::probe(stream),
                    49405 => bu_tls::fixture::serve(stream),
                    49410 => bu_tls::fixture::serve_retry(stream, 32).map(drop),
                    49363..=49365 => submission::ftp(stream, port),
                    49451 => submission::ftp_remove(stream),
                    49453 => clients::telnet_silent(stream),
                    49454 => clients::telnet_hangup(stream),
                    49366..=49368 => submission::smtp(stream, port),
                    49355 => {
                        check(source.port() == 49362)?;
                        let mut bytes = [0; 3];
                        stream.read_exact(&mut bytes)?;
                        check(bytes == *b"hi\xff")?;
                        stream.write_all(b"ok\xff")
                    }
                    49357 => stream.write_all(&2208988800u32.to_be_bytes()),
                    _ => {
                        stream.write_all(b"\xff\xfb\x01welcome\r\n")?;
                        let mut data = Vec::new();
                        stream.take(1024).read_to_end(&mut data)?;
                        check(data.windows(3).any(|b| b == [255, 253, 1]))
                    }
                }
            }));
        } else {
            let socket = UdpSocket::bind(addr)?;
            if matches!(port, 49361 | 49431 | 49432) {
                p.bound = Some(socket)
            } else if port == 49385 {
                p.worker = Some(thread::spawn(move || clients::trace(socket)));
            } else {
                socket.set_read_timeout(Some(TIME))?;
                p.worker = Some(thread::spawn(move || datagram(socket, port)));
            }
        }
        Ok(p)
    }
    /// The socket of a peer that only holds its port, for a runner that has to
    /// give it to another process.
    pub fn held(&self) -> Option<&UdpSocket> {
        self.bound.as_ref()
    }
    pub fn finish(mut self) -> io::Result<()> {
        self.join()
    }
    fn join(&mut self) -> io::Result<()> {
        if let Some(worker) = self.worker.take() {
            if let Some(listener) = self.listener.take() {
                // Wake accept if a client failed before connecting.
                if !worker.is_finished() {
                    let _ = std::net::TcpStream::connect(listener.local_addr()?);
                }
            }
            worker
                .join()
                .map_err(|_| io::Error::other("fixture panicked"))??;
        }
        Ok(())
    }
}
impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.join();
    }
}
fn datagram(s: UdpSocket, port: u16) -> io::Result<()> {
    let mut packet = [0; 4096];
    let (n, client) = s.recv_from(&mut packet)?;
    let q = &packet[..n];
    if port == 49369 {
        return ntp::respond(&s, q, client);
    }
    if port == 49452 {
        return clients::tftp_missing(q, client);
    }
    if port == 49356 {
        check(q == b"hi\xff")?;
        s.send_to(b"ok\xff", client)?;
    } else if matches!(port, 49358 | 49359) {
        let put = port == 49359;
        check(
            q == if put {
                b"\0\x02data\0octet\0"
            } else {
                b"\0\x01data\0octet\0"
            },
        )?;
        let tid = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
        tid.set_read_timeout(Some(TIME))?;
        let (reply, expected): (&[u8], &[u8]) = if put {
            (b"\0\x04\0\0", b"\0\x03\0\x01line\n")
        } else {
            (b"\0\x03\0\x01a\r\n\xff", b"\0\x04\0\x01")
        };
        tid.send_to(reply, client)?;
        let (n, from) = tid.recv_from(&mut packet)?;
        check(from == client && &packet[..n] == expected)?;
        if put {
            tid.send_to(b"\0\x04\0\x01", client)?;
        }
    } else {
        let mut end = 12;
        while let Some(&len) = q.get(end) {
            end += 1;
            if len == 0 {
                break;
            }
            end += len as usize
        }
        let ty = if port == 49352 { 12 } else { 15 };
        check(q.get(end..end + 4) == Some(&[0, ty, 0, 1]))?;
        let mut answer = q[..end + 4].to_vec();
        answer[2..12].copy_from_slice(&[0x85, 0x80, 0, 1, 0, 1, 0, 0, 0, 0]);
        answer.extend([192, 12, 0, ty, 0, 1, 0, 0, 0, 60, 0]);
        if ty == 15 {
            answer.extend([3, 0, 5, 0])
        } else {
            answer.extend([1, 0])
        }
        s.send_to(&answer, client)?;
    }
    Ok(())
}
