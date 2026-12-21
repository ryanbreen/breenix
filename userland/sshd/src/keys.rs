//! Host key files: unencrypted Ed25519 keys in the OpenSSH private-key
//! format. Every system checks the file's permissions and structure; on
//! Breenix the server also derives the public key from the seed and checks
//! that it matches (`libbreenix::ssh::keys::HostKey::from_openssh`).
use crate::{config::Settings, log, Exit};
use std::{
    fs,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

/// Where the server keeps the key it generates on its first start.
pub const DEFAULT_HOST_KEY: &str = "/etc/ssh/ssh_host_ed25519_key";

const BEGIN: &[u8] = b"-----BEGIN OPENSSH PRIVATE KEY-----";
const END: &[u8] = b"-----END OPENSSH PRIVATE KEY-----";
const MAGIC: &[u8] = b"openssh-key-v1\0";
const ED25519: &[u8] = b"ssh-ed25519";

pub struct Key {
    pub path: PathBuf,
    pub text: Vec<u8>,
}

impl Drop for Key {
    fn drop(&mut self) {
        bu_sys::wipe(&mut self.text);
    }
}

/// The keys that loaded. With no key file named, `generate` lets the server
/// make the default key on its first start.
pub struct Loaded {
    pub keys: Vec<Key>,
    pub generate: bool,
}

fn base64(input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut bits = 0u32;
    let mut count = 0;
    let mut padding = 0;
    for &byte in input {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => {
                padding += 1;
                0
            }
            _ => return None,
        };
        if padding > 0 && byte != b'=' {
            return None;
        }
        bits = bits << 6 | u32::from(value);
        count += 1;
        if count == 4 {
            out.extend_from_slice(&bits.to_be_bytes()[1..4 - padding.min(2)]);
            bits = 0;
            count = 0;
        }
    }
    (count == 0 && padding <= 2).then_some(out)
}

fn take<'a>(data: &mut &'a [u8], len: usize) -> Option<&'a [u8]> {
    let (head, tail) = (data.get(..len)?, data.get(len..)?);
    *data = tail;
    Some(head)
}

fn number(data: &mut &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(take(data, 4)?.try_into().ok()?))
}

fn string<'a>(data: &mut &'a [u8]) -> Option<&'a [u8]> {
    let len = number(data)? as usize;
    take(data, len)
}

/// Check the structure of an unencrypted OpenSSH Ed25519 private key.
pub fn check(text: &[u8]) -> bool {
    let mut lines = text.split(|&b| b == b'\n').map(|l| l.trim_ascii());
    if !lines.by_ref().any(|line| line == BEGIN) {
        return false;
    }
    let mut encoded = Vec::new();
    let mut ended = false;
    for line in lines.by_ref() {
        if line == END {
            ended = true;
            break;
        }
        encoded.extend_from_slice(line);
    }
    if !ended || lines.any(|line| !line.is_empty()) {
        return false;
    }
    let Some(mut body) = base64(&encoded) else {
        return false;
    };
    let ok = structure(&body);
    bu_sys::wipe(&mut body);
    bu_sys::wipe(&mut encoded);
    ok.is_some()
}

fn structure(body: &[u8]) -> Option<()> {
    let mut data = body.strip_prefix(MAGIC)?;
    let none = |data: &mut &[u8]| string(data).filter(|s| *s == b"none").map(|_| ());
    none(&mut data)?;
    none(&mut data)?;
    string(&mut data).filter(|s| s.is_empty())?;
    (number(&mut data)? == 1).then_some(())?;
    let mut public_blob = string(&mut data)?;
    let mut private = string(&mut data)?;
    if !data.is_empty() || private.len() % 8 != 0 {
        return None;
    }
    (string(&mut public_blob)? == ED25519).then_some(())?;
    let public = string(&mut public_blob)?;
    (public.len() == 32 && public_blob.is_empty()).then_some(())?;
    (number(&mut private)? == number(&mut private)?).then_some(())?;
    (string(&mut private)? == ED25519).then_some(())?;
    (string(&mut private)? == public).then_some(())?;
    let secret = string(&mut private)?;
    (secret.len() == 64 && &secret[32..] == public).then_some(())?;
    string(&mut private)?;
    private
        .iter()
        .enumerate()
        .all(|(i, &pad)| usize::from(pad) == i + 1)
        .then_some(())
}

fn absolute(path: &Path) -> PathBuf {
    match std::env::current_dir() {
        Ok(dir) if path.is_relative() => dir.join(path),
        _ => path.to_owned(),
    }
}

fn unable(path: &Path, reason: Option<&[u8]>) {
    let name = path.as_os_str().as_bytes();
    if let Some(reason) = reason {
        log(
            &[&[b"Unable to load host key \"", name, b"\": ", reason].concat()],
            0,
        );
    }
    log(&[&[b"Unable to load host key: ", name].concat()], 0);
}

/// Read one key file, reporting why it cannot serve as a host key.
fn load(path: &Path) -> Option<Key> {
    let path = absolute(path);
    let Ok(metadata) = fs::metadata(&path) else {
        unable(&path, None);
        return None;
    };
    if metadata.uid() == bu_sys::user_ids().1 && metadata.mode() & 0o077 != 0 {
        let border = [b'@'; 59];
        let mode = format!("Permissions {:04o} for '", metadata.mode() & 0o777);
        log(
            &[
                &border,
                b"@         WARNING: UNPROTECTED PRIVATE KEY FILE!          @",
                &border,
                &[
                    mode.as_bytes(),
                    path.as_os_str().as_bytes(),
                    b"' are too open.",
                ]
                .concat(),
                b"It is required that your private key files are NOT accessible by others.",
                b"This private key will be ignored.",
            ],
            0,
        );
        unable(&path, Some(b"bad permissions"));
        return None;
    }
    let Ok(text) = fs::read(&path) else {
        unable(&path, None);
        return None;
    };
    let key = Key { path, text };
    if !check(&key.text) {
        unable(&key.path, Some(b"invalid format"));
        return None;
    }
    Some(key)
}

pub fn load_all(settings: &Settings) -> Result<Loaded, Exit> {
    let named = settings.key_files();
    let mut loaded = Loaded {
        keys: Vec::new(),
        generate: named.is_empty() && !settings.test,
    };
    if loaded.generate {
        return Ok(loaded);
    }
    if named.is_empty() {
        // -t with no key named checks the key the server would use, if it
        // was made. A missing one is no error until no key is left.
        if Path::new(DEFAULT_HOST_KEY).exists() {
            loaded.keys.extend(load(Path::new(DEFAULT_HOST_KEY)));
        }
    } else {
        loaded
            .keys
            .extend(named.iter().filter_map(|path| load(path)));
    }
    if loaded.keys.is_empty() {
        return Err(log(&[b"sshd: no hostkeys available -- exiting."], 1));
    }
    Ok(loaded)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(out: &mut Vec<u8>, field: &[u8]) {
        out.extend_from_slice(&(field.len() as u32).to_be_bytes());
        out.extend_from_slice(field);
    }

    fn encode(data: &[u8]) -> Vec<u8> {
        const ALPHABET: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = Vec::new();
        for chunk in data.chunks(3) {
            let word = chunk
                .iter()
                .enumerate()
                .fold(0u32, |w, (i, &b)| w | u32::from(b) << (16 - 8 * i));
            for i in 0..4 {
                out.push(if i <= chunk.len() {
                    ALPHABET[(word >> (18 - 6 * i) & 63) as usize]
                } else {
                    b'='
                });
            }
        }
        out
    }

    /// A key file in the OpenSSH layout check() reads, from fixed bytes: the
    /// check is structural, so the fields need not form a real key pair.
    fn key() -> Vec<u8> {
        let public = [0x11; 32];
        let mut blob = Vec::new();
        put(&mut blob, ED25519);
        put(&mut blob, &public);
        let mut private = Vec::new();
        private.extend_from_slice(&[7, 7, 7, 7, 7, 7, 7, 7]);
        put(&mut private, ED25519);
        put(&mut private, &public);
        put(&mut private, &[[0x22; 32], public].concat());
        put(&mut private, b"test");
        let mut pad = 1;
        while private.len() % 8 != 0 {
            private.push(pad);
            pad += 1;
        }
        let mut body = MAGIC.to_vec();
        put(&mut body, b"none");
        put(&mut body, b"none");
        put(&mut body, b"");
        body.extend_from_slice(&1u32.to_be_bytes());
        put(&mut body, &blob);
        put(&mut body, &private);
        let mut text = [BEGIN, b"\n"].concat();
        for line in encode(&body).chunks(70) {
            text.extend_from_slice(line);
            text.push(b'\n');
        }
        text.extend_from_slice(END);
        text.push(b'\n');
        text
    }

    #[test]
    fn checks_the_key_structure() {
        let key = key();
        assert!(check(&key));
        let mut damaged = key.clone();
        let at = damaged.len() / 2;
        damaged[at] = if damaged[at] == b'A' { b'B' } else { b'A' };
        assert!(!check(&damaged));
        assert!(!check(b"garbage\n"));
    }
}
