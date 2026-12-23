//! Loopback-only test peer for btest, bcapture, and breplay. The identity is
//! deliberately public and self-signed. Never put this in a trust store.
use super::*;

fn bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}
fn der(tag: u8, fields: &[&[u8]]) -> Vec<u8> {
    let body = fields.concat();
    let mut out = vec![tag];
    match body.len() {
        0..=127 => out.push(body.len() as u8),
        128..=255 => out.extend([129, body.len() as u8]),
        _ => {
            out.push(130);
            out.extend((body.len() as u16).to_be_bytes())
        }
    }
    out.extend(body);
    out
}
const GX: &str = "6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296";
// The fixture's P-256 public point is the generator itself. With the
// public test scalars d=k=1, r=Gx and s=(digest+r) mod n (FIPS 186-5).
fn proof(input: &[u8]) -> Vec<u8> {
    let r = bytes(GX);
    let n = bytes("00ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551");
    let mut s = vec![0u8; 33];
    let mut carry = 0;
    for (i, (a, b)) in r.iter().zip(hash(input)).enumerate().rev() {
        let sum = u16::from(*a) + u16::from(b) + carry;
        s[i + 1] = sum as u8;
        carry = sum >> 8;
    }
    s[0] = carry as u8;
    if s >= n {
        let mut borrow = 0;
        for (a, b) in s.iter_mut().zip(n).rev() {
            let d = i16::from(*a) - i16::from(b) - borrow;
            *a = d as u8;
            borrow = i16::from(d < 0);
        }
    }
    while s.len() > 1 && s[0] == 0 && s[1] < 128 {
        s.remove(0);
    }
    der(48, &[&der(2, &[&r]), &der(2, &[&s])])
}
pub(crate) fn identity() -> Vec<u8> {
    let alg = bytes("300a06082a8648ce3d040302");
    let name = bytes("300c310a300806035504030c0154");
    let dates = der(48, &[b"\x17\r200101000000Z", b"\x17\r491231235959Z"]);
    let pubkey = der(
        3,
        &[
            &[0, 4],
            &bytes(GX),
            &bytes("4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5"),
        ],
    );
    let spki = der(
        48,
        &[
            &bytes("301306072a8648ce3d020106082a8648ce3d030107"),
            &pubkey,
        ],
    );
    // A CA certificate for localhost and the loopback address, so a client can
    // name it with --cacert (RFC 5280 sections 4.2.1.6 and 4.2.1.9).
    let names = der(
        48,
        &[
            &der(0x82, &[b"localhost"]),
            &der(0x87, &[&std::net::Ipv4Addr::LOCALHOST.octets()]),
        ],
    );
    let extensions = der(
        48,
        &[
            &der(
                48,
                &[&bytes("0603551d130101ff"), &der(4, &[&bytes("30030101ff")])],
            ),
            &der(48, &[&bytes("0603551d11"), &der(4, &[&names])]),
        ],
    );
    let tbs = der(
        48,
        &[
            &bytes("a003020102020101"),
            &alg,
            &name,
            &dates,
            &name,
            &spki,
            &der(0xa3, &[&extensions]),
        ],
    );
    der(48, &[&tbs, &alg, &der(3, &[&[0], &proof(&tbs)])])
}
#[derive(Default)]
struct Offer {
    session: Vec<u8>,
    x25519: Option<[u8; 32]>,
    p256: Option<ec::Peer>,
    cookie: Vec<u8>,
    /// The whole message except for a cookie extension.
    rest: Vec<u8>,
}
fn offer(mut body: &[u8]) -> io::Result<Offer> {
    let mut offer = Offer::default();
    let whole = body;
    take(&mut body, 34)?;
    offer.session = vector(&mut body, 1)?.to_vec();
    let suites = vector(&mut body, 2)?;
    ensure(suites.chunks_exact(2).any(|s| s == AES.to_be_bytes()))?;
    vector(&mut body, 1)?;
    offer.rest = whole[..whole.len() - body.len()].to_vec();
    let mut ext = vector(&mut body, 2)?;
    while !ext.is_empty() {
        let kind = number(&mut ext, 2)?;
        let mut val = vector(&mut ext, 2)?;
        if kind == 44 {
            offer.cookie = vector(&mut val, 2)?.to_vec();
            continue;
        }
        offer.rest.extend(extension(kind as u16, val));
        if kind == 51 {
            let mut shares = vector(&mut val, 2)?;
            while !shares.is_empty() {
                let group = number(&mut shares, 2)?;
                let key = vector(&mut shares, 2)?;
                match group {
                    29 => offer.x25519 = key.try_into().ok(),
                    23 => offer.p256 = ec::Peer::parse(key),
                    _ => {}
                }
            }
        }
    }
    Ok(offer)
}
fn hello(random: &[u8; 32], session: &[u8], ext: &[u8]) -> Vec<u8> {
    let mut hello = vec![3, 3];
    hello.extend(random);
    hello.extend(sized(1, session));
    hello.extend([19, 1, 0]);
    let mut all = extension(43, &[3, 4]);
    all.extend(ext);
    hello.extend(sized(2, &all));
    message(2, &hello)
}

/// Answer with an X25519 key share.
pub fn serve(stream: std::net::TcpStream) -> io::Result<()> {
    answer(stream, None).map(drop)
}
/// Ask for the first message again with a cookie of `size` bytes, as a
/// server without state does, and then select secp256r1 if the client sent
/// such a share. Returns the selected group. The change_cipher_spec record
/// of the compatibility mode is sent too (RFC 8446 appendix D.4).
pub fn serve_retry(stream: std::net::TcpStream, size: usize) -> io::Result<u16> {
    answer(stream, Some(size))
}

fn answer(mut stream: std::net::TcpStream, cookie: Option<usize>) -> io::Result<u16> {
    ensure(stream.peer_addr()?.ip().is_loopback())?;
    let mut hs = Handshake::default();
    hs.log = hs.next(&mut stream, None, 1)?;
    let mut client = offer(&hs.log[4..])?;
    ensure(client.cookie.is_empty())?;
    if let Some(size) = cookie {
        let cookie: Vec<u8> = (0..size).map(|i| i as u8).collect();
        let retry = hello(&RETRY, &client.session, &extension(44, &sized(2, &cookie)));
        plain(&mut stream, &retry)?;
        stream.write_all(&[20, 3, 3, 0, 1, 1])?;
        let again = hs.next(&mut stream, None, 1)?;
        let first = client.rest;
        client = offer(&again[4..])?;
        // Only the cookie may be new (section 4.1.2).
        ensure(client.cookie == cookie && client.rest == first)?;
        hs.log = retried(&hs.log, &retry, &again);
    }
    let p256 = client.p256.filter(|_| cookie.is_some());
    let (group, public, shared) = if let Some(peer) = p256 {
        let secret = ec::Secret::new(random()?);
        (23, secret.public().to_vec(), secret.shared(peer))
    } else {
        let private = random()?;
        let peer = client
            .x25519
            .ok_or_else(|| invalid("fixture requires X25519"))?;
        let public = x25519_basepoint(&private).to_vec();
        (29, public, shared_x25519(&private, &peer)?)
    };
    let share = extension(51, &extension(group, &public));
    let reply = hello(&random()?, &client.session, &share);
    plain(&mut stream, &reply)?;
    hs.log.extend(reply);
    let mut keys = Schedule::new(AES, shared, &hs.log);
    let start = hs.log.len();
    hs.log.extend(message(8, &[0, 0]));
    #[cfg(test)]
    hs.log
        .extend(message(13, &[0, 0, 8, 0, 13, 0, 4, 0, 2, 4, 3]));
    let mut entry = sized(3, &identity());
    entry.extend([0, 0]);
    let mut chain = vec![0];
    chain.extend(sized(3, &entry));
    hs.log.extend(message(11, &chain));
    hs.log
        .extend(message(15, &extension(0x403, &proof(&signed(&hs.log)))));
    hs.log.extend(message(20, &keys.server.finished(&hs.log)));
    // Exercise reassembly across a record boundary inside Certificate.
    keys.server
        .send(&mut stream, 22, &hs.log[start..start + 32])?;
    keys.server.send(&mut stream, 22, &hs.log[start + 32..])?;
    let (mut rx, mut tx) = keys.application(AES, &hs.log);
    #[cfg(test)]
    {
        let cert = hs.next(&mut stream, Some(&mut keys.client), 11)?;
        ensure(cert == message(11, &[0; 4]))?;
        hs.log.extend(cert);
    }
    let finish = hs.next(&mut stream, Some(&mut keys.client), 20)?;
    ensure(ct_eq(&finish[4..], &keys.client.finished(&hs.log)))?;
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        let (t, data) = rx.recv(&mut stream, false)?;
        ensure(t == 23 && request.len() + data.len() <= 8192)?;
        request.extend(data);
    }
    ensure(request.starts_with(b"GET /secure HTTP/1."))?;
    tx.send(
        &mut stream,
        23,
        b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 4\r\n\r\ntls\n",
    )?;
    tx.send(&mut stream, 21, &[1, 0])?;
    Ok(group)
}

#[cfg(test)]
fn fetch(
    serve: impl FnOnce(std::net::TcpStream) -> io::Result<()> + Send + 'static,
) -> io::Result<()> {
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let socket = TcpStream::connect(listener.local_addr()?)?;
    let listener_name = listener.local_addr()?.ip().to_string();
    let worker = std::thread::spawn(move || serve(listener.accept()?.0));
    let mut client = Client::connect(socket, listener_name.as_bytes(), false)?;
    client.write_all(b"GET /secure HTTP/1.1\r\n\r\n")?;
    let mut response = Vec::new();
    client.read_to_end(&mut response)?;
    worker.join().unwrap()?;
    assert!(response.ends_with(b"tls\n"));
    Ok(())
}
#[test]
fn optional_certificate() -> io::Result<()> {
    fetch(serve)
}
#[test]
fn retry_with_a_cookie_and_secp256r1() -> io::Result<()> {
    // The longer cookie pushes the second ClientHello past one record.
    for size in [32, 20_000] {
        fetch(move |stream| ensure(serve_retry(stream, size)? == 23))?;
    }
    Ok(())
}
