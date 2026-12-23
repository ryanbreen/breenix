use super::*;

/// Certificate authorities that the user names.
pub struct Authorities(Vec<Vec<u8>>);
impl Authorities {
    /// Read PEM or DER certificates. None when the text holds no authority.
    pub fn read(text: &[u8]) -> Option<Self> {
        let mut roots = Vec::new();
        cert::import(text, &mut roots);
        (!roots.is_empty()).then_some(Self(roots))
    }
}

/// Blocking HTTP transport. A truncated stream is an error, including EOF
/// without an authenticated close_notify. Each direction has its own keys.
pub struct Client<S> {
    stream: S,
    tx: Traffic,
    rx: Traffic,
    pending: io::Cursor<Vec<u8>>,
    post: Vec<u8>,
    closed: bool,
    failed: bool,
}
impl<S: Read + Write> Client<S> {
    /// Disabling path and name validation leaves CertificateVerify, Finished,
    /// and record authentication mandatory.
    pub fn connect(stream: S, host: &[u8], check_certificate: bool) -> io::Result<Self> {
        let roots = check_certificate.then(cert::anchors).transpose()?;
        Self::handshake(stream, host, roots)
    }
    /// Trust only these authorities, in place of the system's.
    pub fn connect_trusting(stream: S, host: &[u8], roots: &Authorities) -> io::Result<Self> {
        Self::handshake(stream, host, Some(roots.0.clone()))
    }
    fn handshake(mut stream: S, host: &[u8], roots: Option<Vec<Vec<u8>>>) -> io::Result<Self> {
        let private = random()?;
        let p256 = ec::Secret::new(random()?);
        let mut hs = Handshake {
            log: client_hello(host, &x25519_basepoint(&private), &p256.public())?,
            pending: vec![],
        };
        plain(&mut stream, &hs.log)?;
        let mut hello = hs.next(&mut stream, None, 2)?;
        ensure(hs.pending.is_empty())?;
        let mut promised = None;
        if let Some((suite, cookie)) = retry_request(&hello[4..])? {
            let again = hello_again(&hs.log, cookie)?;
            plain(&mut stream, &again)?;
            hs.log = retried(&hs.log, &hello, &again);
            promised = Some(suite);
            hello = hs.next(&mut stream, None, 2)?;
            ensure(hs.pending.is_empty())?;
        }
        let (suite, share) = server_hello(&hello[4..])?;
        ensure(promised.is_none_or(|retry| retry == suite))?;
        hs.log.extend(hello);
        let shared = match share {
            Share::X25519(key) => shared_x25519(&private, &key)?,
            Share::P256(point) => p256.shared(point),
        };
        let mut keys = Schedule::new(suite, shared, &hs.log);

        let ee = hs.next(&mut stream, Some(&mut keys.server), 8)?;
        let mut body = &ee[4..];
        let mut ext = vector(&mut body, 2)?;
        ensure(body.is_empty())?;
        let (mut name, mut groups) = (false, false);
        while !ext.is_empty() {
            let t = number(&mut ext, 2)?;
            let mut value = vector(&mut ext, 2)?;
            match t {
                0 if !name && value.is_empty() => name = true,
                10 if !groups => {
                    let list = vector(&mut value, 2)?;
                    ensure(!list.is_empty() && list.len() % 2 == 0 && value.is_empty())?;
                    groups = true
                }
                _ => return Err(invalid("unexpected encrypted extension")),
            }
        }
        hs.log.extend(ee);
        let mut certs = hs.next_one_of(&mut stream, Some(&mut keys.server), &[11, 13])?;
        let requested = certs[0] == 13;
        if requested {
            // RFC 8446 section 4.3.2 requires an empty context and signature algorithms.
            let mut request = &certs[4..];
            ensure(vector(&mut request, 1)?.is_empty())?;
            let mut extensions = vector(&mut request, 2)?;
            ensure(request.is_empty())?;
            let mut algorithms = false;
            while !extensions.is_empty() {
                let kind = number(&mut extensions, 2)?;
                let mut data = vector(&mut extensions, 2)?;
                if kind == 13 {
                    let list = vector(&mut data, 2)?;
                    ensure(
                        !algorithms && !list.is_empty() && list.len() % 2 == 0 && data.is_empty(),
                    )?;
                    algorithms = true;
                }
            }
            ensure(algorithms)?;
            hs.log.extend(certs);
            certs = hs.next(&mut stream, Some(&mut keys.server), 11)?;
        }
        let chain = certificates(&certs[4..])?;
        hs.log.extend(certs);
        let proof = hs.next(&mut stream, Some(&mut keys.server), 15)?;
        let mut body = &proof[4..];
        let scheme = number(&mut body, 2)? as u16;
        ensure(matches!(scheme, 0x403 | 0x503 | 0x804..=0x806))?;
        let sig = vector(&mut body, 2)?;
        ensure(body.is_empty())?;
        cert::verify(
            &chain,
            host,
            roots.as_deref(),
            scheme,
            &signed(&hs.log),
            sig,
        )?;
        hs.log.extend(proof);
        let finished = hs.next(&mut stream, Some(&mut keys.server), 20)?;
        ensure(hs.pending.is_empty() && ct_eq(&finished[4..], &keys.server.finished(&hs.log)))?;
        hs.log.extend(finished);
        let (tx, rx) = keys.application(suite, &hs.log);
        if requested {
            let empty = message(11, &[0; 4]);
            keys.client.send(&mut stream, 22, &empty)?;
            hs.log.extend(empty);
        }
        let response = message(20, &keys.client.finished(&hs.log));
        keys.client.send(&mut stream, 22, &response)?;
        Ok(Self {
            stream,
            tx,
            rx,
            pending: io::Cursor::default(),
            post: Vec::new(),
            closed: false,
            failed: false,
        })
    }
    fn refill(&mut self) -> io::Result<()> {
        let (kind, data) = self.rx.recv(&mut self.stream, false)?;
        match kind {
            22 if !data.is_empty() => {
                self.post.extend(data);
                while let Some(n) = complete(&self.post)? {
                    match self.post[0] {
                        4 => {} // NewSessionTicket. This client never resumes a session.
                        24 if n == self.post.len() && n == 5 && self.post[4] <= 1 => {
                            self.rx.update();
                            if self.post[4] == 1 {
                                self.tx.send(&mut self.stream, 22, &message(24, &[0]))?;
                                self.tx.update();
                            }
                        }
                        _ => return Err(invalid("unexpected post-handshake message")),
                    }
                    self.post.drain(..n);
                }
            }
            23 if self.post.is_empty() => self.pending = io::Cursor::new(data),
            21 if data == [1, 0] && self.post.is_empty() => self.closed = true,
            _ => return Err(invalid("unexpected TLS record or alert")),
        }
        Ok(())
    }
}
impl<S: Read + Write> Read for Client<S> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        ensure(!self.failed)?;
        while !out.is_empty()
            && !self.closed
            && self.pending.position() as usize == self.pending.get_ref().len()
        {
            self.failed = true;
            self.refill()?;
            self.failed = false;
        }
        self.pending.read(out)
    }
}
impl<S: Read + Write> Write for Client<S> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        ensure(!self.failed && !self.closed)?;
        let n = data.len().min(16384);
        if n > 0 {
            self.failed = true;
            self.tx.send(&mut self.stream, 23, &data[..n])?;
            self.failed = false;
        }
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}
