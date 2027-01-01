//! One-shot boot publication protocol. The guest writes the image before the
//! manifest and can acknowledge only the attempt identified by the manager.
use crate::sha256::sha256;

pub const MANIFEST_MAX: usize = 512;
pub const MAX_IMAGE: usize = 512 << 20;
pub type Token = [u8; 32];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub token: Token,
    pub commit: [u8; 40],
    pub size: usize,
    pub digest: [u8; 32],
    base: [u8; 32],
    root: Option<[u8; 26]>,
    running: Option<[u8; 32]>,
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

pub fn decode_hex<const N: usize>(text: &[u8]) -> Option<[u8; N]> {
    if text.len() != N * 2 { return None; }
    let mut digest = [0; N];
    for (byte, pair) in digest.iter_mut().zip(text.chunks_exact(2)) {
        *byte = hex(pair[0])? << 4 | hex(pair[1])?;
    }
    Some(digest)
}

pub fn token(text: &[u8]) -> Option<Token> {
    let bytes: Token = text.try_into().ok()?;
    bytes.iter().all(|&b| hex(b).is_some()).then_some(bytes)
}

/// A manifest as a slot record keeps it. Its `running` line has no use once the slots are written, and an earlier
/// manager, which the firmware still offers, takes a record with that line for a broken one.
pub fn for_record(text: &[u8]) -> &[u8] {
    match text.windows(9).position(|part| part == b"\nrunning ") {
        Some(end) => &text[..=end],
        None => text,
    }
}

impl Manifest {
    pub fn parse(text: &[u8]) -> Option<Self> {
        if text.len() > MANIFEST_MAX { return None; }
        let mut lines = text.strip_suffix(b"\n")?.split(|&b| b == b'\n');
        let paired = match lines.next()? {
            b"BREENIX-FLASH 1" => false,
            b"BREENIX-FLASH 2" => true,
            _ => return None,
        };
        let token = token(lines.next()?)?;
        let commit: [u8; 40] = lines.next()?.try_into().ok()?;
        decode_hex::<20>(&commit)?;
        let length = lines.next()?;
        if length.is_empty() || length[0] == b'0' || !length.iter().all(u8::is_ascii_digit) {
            return None;
        }
        let size = core::str::from_utf8(length).ok()?.parse::<usize>().ok()?;
        if size > MAX_IMAGE { return None; }
        let digest = decode_hex(lines.next()?)?;
        let base = decode_hex(lines.next()?)?;
        let root = if paired {
            let name: [u8; 26] = lines.next()?.try_into().ok()?;
            if &name[..4] != b"gen-" || name[12] != b'T' || &name[19..] != b"Z-metal"
                || !name[4..12].iter().chain(&name[13..19]).all(u8::is_ascii_digit)
            {
                return None;
            }
            Some(name)
        } else {
            None
        };
        let running = match lines.next() {
            Some(line) => Some(decode_hex(line.strip_prefix(b"running ")?)?),
            None => None,
        };
        if lines.next().is_some() { return None; }
        Some(Self { token, commit, size, digest, base, root, running })
    }

    pub fn root(&self) -> Option<&[u8]> {
        self.root.as_ref().map(|name| name.as_slice())
    }

    pub fn matches_base(&self, note: &[u8]) -> bool {
        sha256(note) == self.base
    }

    /// Whether the flash says that it was made while the slot with this note ran. One that says nothing was made
    /// while CURRENT ran, or its tool could not tell.
    pub fn names_running(&self, note: &[u8]) -> bool {
        self.running == Some(sha256(note))
    }

    pub fn verifies(&self, image: &[u8]) -> bool {
        image.len() == self.size && sha256(image) == self.digest
    }
}
