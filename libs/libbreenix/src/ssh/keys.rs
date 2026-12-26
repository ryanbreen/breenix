//! SSH keys: the server's Ed25519 host key and public-key blobs.
//!
//! Formats:
//! - Ed25519 public-key blobs (RFC 8709 section 4): `string "ssh-ed25519" || string key(32)`.
//! - Public-key lines, as in `.pub` and `authorized_keys` files: `type base64(blob) [comment]`,
//!   for ssh-ed25519 and ssh-rsa keys.
//! - Private keys in the OpenSSH key format (`openssh-key-v1`, unencrypted).
//! - Fingerprints: `SHA256:` and the unpadded base64 of the blob's SHA-256.
//!
//! This module holds no compiled-in key material: host keys are generated per
//! machine (`HostKey::generate`) and read back from files.

use crate::crypto::ed25519::{self, SigningKey};
use crate::crypto::sha256::sha256;

use super::SshBuf;

pub const ED25519: &str = "ssh-ed25519";
pub const RSA: &str = "ssh-rsa";

const OPENSSH_BEGIN: &str = "-----BEGIN OPENSSH PRIVATE KEY-----";
const OPENSSH_END: &str = "-----END OPENSSH PRIVATE KEY-----";
const OPENSSH_MAGIC: &[u8] = b"openssh-key-v1\0";

// ==========================================================================
// Ed25519 keys
// ==========================================================================

/// Encode an Ed25519 public key as an SSH public-key blob.
pub fn ed25519_public_blob(public: &[u8; ed25519::PUBLIC_KEY_LEN]) -> Vec<u8> {
    let mut blob = Vec::with_capacity(4 + ED25519.len() + 4 + public.len());
    SshBuf::put_string(&mut blob, ED25519.as_bytes());
    SshBuf::put_string(&mut blob, public);
    blob
}

/// An Ed25519 private key with SSH encodings: the server's host key.
pub struct Ed25519Key {
    key: SigningKey,
}

impl Ed25519Key {
    pub fn from_seed(seed: &[u8; ed25519::SEED_LEN]) -> Self {
        Self { key: SigningKey::from_seed(seed) }
    }

    /// A new key from `random`, which must fill the buffer from a credited source.
    pub fn generate(random: impl FnOnce(&mut [u8]) -> Result<(), &'static str>) -> Result<Self, &'static str> {
        let mut seed = [0u8; ed25519::SEED_LEN];
        random(&mut seed)?;
        let key = Self::from_seed(&seed);
        for byte in seed.iter_mut() {
            unsafe { core::ptr::write_volatile(byte, 0) };
        }
        Ok(key)
    }

    pub fn public_key_blob(&self) -> Vec<u8> {
        ed25519_public_blob(&self.key.public_key())
    }

    pub fn fingerprint(&self) -> [u8; 32] {
        sha256(&self.public_key_blob())
    }

    /// The `ssh-ed25519 <base64> <comment>` line of a `.pub` file.
    pub fn public_line(&self, comment: &str) -> String {
        public_line(&self.public_key_blob(), comment)
    }

    /// The key in the OpenSSH private-key format, unencrypted. `check` is the
    /// format's random check value.
    pub fn to_openssh(&self, comment: &str, check: u32) -> String {
        let public = self.key.public_key();
        let mut private = Vec::with_capacity(160 + comment.len());
        SshBuf::put_u32(&mut private, check);
        SshBuf::put_u32(&mut private, check);
        SshBuf::put_string(&mut private, ED25519.as_bytes());
        SshBuf::put_string(&mut private, &public);
        let mut secret = [0u8; 64];
        secret[..32].copy_from_slice(self.key.seed());
        secret[32..].copy_from_slice(&public);
        SshBuf::put_string(&mut private, &secret);
        for byte in secret.iter_mut() {
            unsafe { core::ptr::write_volatile(byte, 0) };
        }
        SshBuf::put_string(&mut private, comment.as_bytes());
        let mut pad = 1u8;
        while private.len() % 8 != 0 {
            private.push(pad);
            pad += 1;
        }

        let mut body = Vec::with_capacity(64 + private.len());
        body.extend_from_slice(OPENSSH_MAGIC);
        SshBuf::put_string(&mut body, b"none");
        SshBuf::put_string(&mut body, b"none");
        SshBuf::put_string(&mut body, b"");
        SshBuf::put_u32(&mut body, 1);
        SshBuf::put_string(&mut body, &self.public_key_blob());
        SshBuf::put_string(&mut body, &private);
        for byte in private.iter_mut() {
            unsafe { core::ptr::write_volatile(byte, 0) };
        }

        let encoded = base64_encode(&body, true);
        let mut text = String::with_capacity(encoded.len() + 80);
        text.push_str(OPENSSH_BEGIN);
        text.push('\n');
        for line in encoded.as_bytes().chunks(70) {
            text.push_str(core::str::from_utf8(line).unwrap_or(""));
            text.push('\n');
        }
        text.push_str(OPENSSH_END);
        text.push('\n');
        text
    }

    /// Read an unencrypted OpenSSH-format Ed25519 private key.
    pub fn from_openssh(text: &str) -> Result<Self, &'static str> {
        let body = decode_pem_block(text, OPENSSH_BEGIN, OPENSSH_END)?;
        if !body.starts_with(OPENSSH_MAGIC) {
            return Err("not an openssh-key-v1 private key");
        }
        let mut pos = OPENSSH_MAGIC.len();
        let field = |pos: &mut usize| SshBuf::get_string(&body, pos).ok_or("truncated private key");
        if field(&mut pos)? != b"none" || field(&mut pos)? != b"none" || !field(&mut pos)?.is_empty() {
            return Err("encrypted private keys are not supported");
        }
        if SshBuf::get_u32(&body, &mut pos) != Some(1) {
            return Err("a private key file must hold one key");
        }
        let public_blob = field(&mut pos)?;
        let private = field(&mut pos)?;
        if pos != body.len() {
            return Err("trailing data after the private key");
        }

        let mut at = 0;
        let check1 = SshBuf::get_u32(private, &mut at).ok_or("truncated private section")?;
        let check2 = SshBuf::get_u32(private, &mut at).ok_or("truncated private section")?;
        if check1 != check2 {
            return Err("private key check values differ");
        }
        let get = |at: &mut usize| SshBuf::get_string(private, at).ok_or("truncated private section");
        if get(&mut at)? != ED25519.as_bytes() {
            return Err("only ssh-ed25519 OpenSSH private keys are supported");
        }
        let public = get(&mut at)?;
        let secret = get(&mut at)?;
        let _comment = get(&mut at)?;
        let padding = &private[at..];
        if padding.len() >= 8 || padding.iter().enumerate().any(|(i, byte)| *byte as usize != i + 1) {
            return Err("bad private key padding");
        }
        if public.len() != 32 || secret.len() != 64 || &secret[32..] != public {
            return Err("bad ssh-ed25519 private key");
        }
        let mut seed = [0u8; 32];
        seed.copy_from_slice(&secret[..32]);
        let key = Self::from_seed(&seed);
        for byte in seed.iter_mut() {
            unsafe { core::ptr::write_volatile(byte, 0) };
        }
        if key.key.public_key() != public || key.public_key_blob() != public_blob {
            return Err("the private key does not match its public key");
        }
        Ok(key)
    }
}

/// The server's host key.
pub type HostKey = Ed25519Key;

/// Parse the key type string from an SSH public-key blob.
pub fn key_type_from_blob(blob: &[u8]) -> Option<String> {
    let mut pos = 0;
    let key_type = SshBuf::get_string(blob, &mut pos)?;
    Some(String::from_utf8_lossy(key_type).into_owned())
}

// ==========================================================================
// Public-key lines and fingerprints
// ==========================================================================

/// `type base64(blob) comment`, the line `.pub` and `authorized_keys` files hold.
pub fn public_line(blob: &[u8], comment: &str) -> String {
    let key_type = key_type_from_blob(blob).unwrap_or_default();
    let mut line = format!("{} {}", key_type, base64_encode(blob, true));
    if !comment.is_empty() {
        line.push(' ');
        line.push_str(comment);
    }
    line
}

/// Parse `type base64 [comment]`: the blob, when its embedded type is `type`.
/// A line starting with anything but a key type (such as options) is refused.
pub fn parse_public_line(line: &str) -> Option<Vec<u8>> {
    let mut words = line.split_ascii_whitespace();
    let key_type = words.next()?;
    if key_type != ED25519 && key_type != RSA {
        return None;
    }
    let blob = base64_decode(words.next()?.as_bytes()).ok()?;
    if key_type_from_blob(&blob)? != key_type {
        return None;
    }
    Some(blob)
}

/// `SHA256:<unpadded base64>`, as OpenSSH prints fingerprints.
pub fn fingerprint_text(blob: &[u8]) -> String {
    format!("SHA256:{}", base64_encode(&sha256(blob), false))
}

// ==========================================================================
// PEM and base64
// ==========================================================================

fn decode_pem_block(
    pem: &str,
    begin_marker: &str,
    end_marker: &str,
) -> Result<Vec<u8>, &'static str> {
    let begin = pem.find(begin_marker).ok_or("missing PEM begin marker")?;
    let body_start = begin + begin_marker.len();
    let end = pem[body_start..]
        .find(end_marker)
        .ok_or("missing PEM end marker")?
        + body_start;

    let mut b64 = Vec::new();
    for byte in pem[body_start..end].bytes() {
        if byte == b'\r' || byte == b'\n' || byte == b'\t' || byte == b' ' {
            continue;
        }
        b64.push(byte);
    }

    base64_decode(&b64)
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Base64 (RFC 4648 section 4), padded or not.
pub fn base64_encode(input: &[u8], pad: bool) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let value = (chunk[0] as u32) << 16
            | (*chunk.get(1).unwrap_or(&0) as u32) << 8
            | *chunk.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(BASE64[(value >> (18 - 6 * i)) as usize & 63] as char);
            } else if pad {
                out.push('=');
            }
        }
    }
    out
}

/// Decode padded base64 (RFC 4648 section 4).
pub fn base64_decode(input: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut chunk = [0u8; 4];
    let mut chunk_len = 0usize;
    let mut ended = false;

    for &byte in input {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => 64,
            _ => return Err("invalid base64 character"),
        };
        if ended {
            return Err("data after base64 padding");
        }

        chunk[chunk_len] = value;
        chunk_len += 1;
        if chunk_len != 4 {
            continue;
        }

        if chunk[0] == 64 || chunk[1] == 64 || (chunk[2] == 64 && chunk[3] != 64) {
            return Err("invalid base64 padding");
        }

        out.push((chunk[0] << 2) | (chunk[1] >> 4));
        if chunk[2] != 64 {
            out.push((chunk[1] << 4) | (chunk[2] >> 2));
        }
        if chunk[3] != 64 {
            out.push((chunk[2] << 6) | chunk[3]);
        }
        ended = chunk[3] == 64;

        chunk_len = 0;
    }

    if chunk_len != 0 {
        return Err("truncated base64 data");
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ssh-keys-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ssh_keygen(args: &[&str]) -> std::process::Output {
        let output = Command::new("ssh-keygen").args(args).output()
            .expect("ssh-keygen (OpenSSH) is a host-test prerequisite");
        assert!(output.status.success(), "ssh-keygen {:?}: {}", args, String::from_utf8_lossy(&output.stderr));
        output
    }

    #[test]
    fn written_host_key_is_read_back_by_openssh_and_by_us() {
        let dir = scratch("write");
        let key = Ed25519Key::from_seed(&[7u8; 32]);
        let path = dir.join("ssh_host_ed25519_key");
        std::fs::write(&path, key.to_openssh("breenix host key", 0x1234_5678)).unwrap();
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        let derived = ssh_keygen(&["-y", "-f", path.to_str().unwrap()]);
        let line = String::from_utf8(derived.stdout).unwrap();
        assert_eq!(parse_public_line(line.trim()).unwrap(), key.public_key_blob());
        let reread = Ed25519Key::from_openssh(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(reread.public_key_blob(), key.public_key_blob());
        let fingerprint = ssh_keygen(&["-l", "-E", "sha256", "-f", path.to_str().unwrap()]);
        let fingerprint = String::from_utf8(fingerprint.stdout).unwrap();
        assert!(fingerprint.contains(&fingerprint_text(&key.public_key_blob())), "{fingerprint}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn encrypted_or_altered_private_keys_are_refused() {
        let dir = scratch("refuse");
        let path = dir.join("id_ed25519");
        ssh_keygen(&["-q", "-t", "ed25519", "-N", "a passphrase", "-f", path.to_str().unwrap()]);
        assert!(Ed25519Key::from_openssh(&std::fs::read_to_string(&path).unwrap()).is_err());
        let text = Ed25519Key::from_seed(&[9u8; 32]).to_openssh("", 1);
        let mut body = decode_pem_block(&text, OPENSSH_BEGIN, OPENSSH_END).unwrap();
        let last = body.len() - 20;
        body[last] ^= 1;
        let altered = format!("{}\n{}\n{}\n", OPENSSH_BEGIN, base64_encode(&body, true), OPENSSH_END);
        assert!(Ed25519Key::from_openssh(&altered).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn public_lines_need_a_known_type_that_matches_the_blob() {
        let blob = Ed25519Key::from_seed(&[1u8; 32]).public_key_blob();
        let line = public_line(&blob, "operator@host");
        assert_eq!(parse_public_line(&line), Some(blob.clone()));
        assert_eq!(parse_public_line(&line.replacen("ssh-ed25519", "ssh-rsa", 1)), None);
        assert_eq!(parse_public_line(&format!("command=\"true\" {}", line)), None);
        assert_eq!(parse_public_line("ssh-ed25519 !!!!"), None);
        for size in 0..6 {
            let data: Vec<u8> = (0..size as u8).collect();
            assert_eq!(base64_decode(base64_encode(&data, true).as_bytes()).unwrap(), data);
        }
    }
}
