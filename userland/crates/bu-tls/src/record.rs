//! RFC 8446 §§5 and 7. Both suites use SHA-256. The AEAD inputs are at
//! most one TLS record, and a traffic key is retired before 2^24 records.
use super::*;

pub(super) const AES: u16 = 0x1301;
pub(super) const CHACHA: u16 = 0x1303;

pub(super) fn hash(bytes: &[u8]) -> [u8; 32] {
    let mut d = bu_hash::new("sha2", Some(256)).unwrap();
    d.update(bytes);
    d.finish().try_into().unwrap()
}

// RFC 2104. Every key in this schedule fits a single SHA-256 block.
pub(super) fn hmac(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut inner = vec![0x36; 64];
    let mut outer = vec![0x5c; 64];
    for (i, b) in key.iter().enumerate() {
        inner[i] ^= b;
        outer[i] ^= b;
    }
    inner.extend(msg);
    outer.extend(hash(&inner));
    hash(&outer)
}

// HKDF-Expand-Label. All requested lengths fit T(1) of RFC 5869 §2.3.
fn label<const N: usize>(key: &[u8; 32], name: &[u8], context: &[u8]) -> [u8; N] {
    let mut info = vec![0, N as u8, (6 + name.len()) as u8];
    info.extend(b"tls13 ");
    info.extend(name);
    info.push(context.len() as u8);
    info.extend(context);
    info.push(1);
    hmac(key, &info)[..N].try_into().unwrap()
}
pub(super) fn derive(key: &[u8; 32], name: &[u8], messages: &[u8]) -> [u8; 32] {
    label(key, name, &hash(messages))
}

pub(super) enum Cipher {
    Aes(Box<aes::Aes128>),
    ChaCha([u8; 32]),
}
impl Cipher {
    pub(super) fn aes(key: &[u8; 16]) -> Self {
        Self::Aes(Box::new(aes::Aes128::new(key)))
    }
    fn xor(&self, nonce: &[u8; 12], data: &mut [u8]) {
        match self {
            Self::ChaCha(key) => chacha::chacha20_xor(key, 1, nonce, data),
            Self::Aes(c) => {
                for (i, chunk) in data.chunks_mut(64).enumerate() {
                    let mut blocks = [[0; 16]; 4];
                    for (j, b) in blocks.iter_mut().enumerate() {
                        b[..12].copy_from_slice(nonce);
                        b[12..].copy_from_slice(&((i * 4 + j + 2) as u32).to_be_bytes());
                    }
                    c.encrypt_blocks(&mut blocks);
                    for (b, k) in chunk.iter_mut().zip(blocks.into_iter().flatten()) {
                        *b ^= k
                    }
                }
            }
        }
    }
    fn tag(&self, nonce: &[u8; 12], aad: &[u8], data: &[u8]) -> [u8; 16] {
        match self {
            Self::ChaCha(key) => {
                let otk = chacha::chacha20_block(key, 0, nonce);
                let mut mac = Vec::new();
                for input in [aad, data] {
                    mac.extend(input);
                    mac.resize(mac.len().next_multiple_of(16), 0);
                }
                for input in [aad, data] {
                    mac.extend((input.len() as u64).to_le_bytes())
                }
                poly1305::poly1305(otk[..32].try_into().unwrap(), &mac)
            }
            Self::Aes(c) => {
                let mut h = [0; 16];
                c.encrypt_block(&mut h);
                let mut block = [0; 16];
                block[..12].copy_from_slice(nonce);
                block[15] = 1;
                c.encrypt_block(&mut block);
                for (b, g) in block.iter_mut().zip(aes::ghash(&h, aad, data)) {
                    *b ^= g
                }
                block
            }
        }
    }
    pub(super) fn seal(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8]) -> [u8; 16] {
        self.xor(nonce, data);
        self.tag(nonce, aad, data)
    }
}

pub(super) struct Traffic {
    suite: u16,
    secret: [u8; 32],
    iv: [u8; 12],
    cipher: Cipher,
    seq: u64,
}
pub(super) fn frame(r: &mut impl Read) -> io::Result<([u8; 5], Vec<u8>)> {
    let mut header = [0; 5];
    r.read_exact(&mut header)?;
    let len = u16::from_be_bytes([header[3], header[4]]) as usize;
    ensure(len <= 16640 && len > 0)?;
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    Ok((header, body))
}
impl Traffic {
    pub(super) fn new(suite: u16, secret: [u8; 32]) -> Self {
        let cipher = match suite {
            AES => Cipher::aes(&label(&secret, b"key", &[])),
            CHACHA => Cipher::ChaCha(label(&secret, b"key", &[])),
            _ => unreachable!("validated suite"),
        };
        Self {
            suite,
            secret,
            iv: label(&secret, b"iv", &[]),
            cipher,
            seq: 0,
        }
    }
    pub(super) fn update(&mut self) {
        *self = Self::new(self.suite, label(&self.secret, b"traffic upd", &[]))
    }
    pub(super) fn finished(&self, messages: &[u8]) -> [u8; 32] {
        hmac(
            &label::<32>(&self.secret, b"finished", &[]),
            &hash(messages),
        )
    }
    fn nonce(&mut self) -> io::Result<[u8; 12]> {
        ensure(self.seq < 1 << 24)?;
        let mut nonce = self.iv;
        for (b, n) in nonce[4..].iter_mut().zip(self.seq.to_be_bytes()) {
            *b ^= n
        }
        self.seq += 1;
        Ok(nonce)
    }
    pub(super) fn send(&mut self, w: &mut impl Write, kind: u8, plain: &[u8]) -> io::Result<()> {
        ensure(plain.len() <= 16384)?;
        let len = ((plain.len() + 17) as u16).to_be_bytes();
        let hdr = [23, 3, 3, len[0], len[1]];
        let mut data = plain.to_vec();
        data.push(kind);
        let nonce = self.nonce()?;
        let tag = self.cipher.seal(&nonce, &hdr, &mut data);
        w.write_all(&hdr)?;
        w.write_all(&data)?;
        w.write_all(&tag)?;
        w.flush()
    }
    pub(super) fn recv(&mut self, r: &mut impl Read, handshake: bool) -> io::Result<(u8, Vec<u8>)> {
        loop {
            let (hdr, mut data) = frame(r)?;
            if handshake && hdr[0] == 20 && data == [1] {
                continue;
            }
            ensure(hdr[..3] == [23, 3, 3] && (17..=16401).contains(&data.len()))?;
            let n = data.len() - 16;
            let nonce = self.nonce()?;
            if !ct_eq(&self.cipher.tag(&nonce, &hdr, &data[..n]), &data[n..]) {
                return Err(invalid("TLS authentication failed"));
            }
            data.truncate(n);
            self.cipher.xor(&nonce, &mut data);
            while data.last() == Some(&0) {
                data.pop();
            }
            let kind = data
                .pop()
                .ok_or_else(|| invalid("missing TLS content type"))?;
            return Ok((kind, data));
        }
    }
}
