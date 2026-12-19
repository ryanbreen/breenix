//! Suite adapter only. Reproduce the labels of the captured fixture invocations.
#![forbid(unsafe_code)]
use std::{env, fs::File, io::Read};

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut text = String::new();
    for byte in bytes {
        write!(text, "{byte:02x}").unwrap();
    }
    text
}

fn vectors() {
    // RFC 1321 A.5, NIST SHA examples ("abc"), RFC 7693 Appendix A.
    for (name, bits, expected) in [
        ("md5", None, "900150983cd24fb0d6963f7d28e17f72"),
        ("sha1", None, "a9993e364706816aba3e25717850c26c9cd0d89d"),
        ("sha224", None, "23097d223405d8228642a477bda255b32aadbce4bda0b3f7e36c9da7"),
        ("sha256", None, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
        ("sha384", None, "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7"),
        ("sha512", None, "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"),
        ("sha3", Some(256), "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532"),
        ("blake2b", None, "ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d17d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923"),
    ] {
        let mut hash = bu_hash::new(name,bits).unwrap();
        hash.update(b"a");
        hash.update(b"");
        hash.update(b"bc");
        assert_eq!(hex(&hash.finish()),expected,"{name}");
    }
    let mut hash = bu_hash::new("crc32b", None).unwrap();
    hash.update(b"123456789");
    assert_eq!(hex(&hash.finish()), "cbf43926");
}

fn main() {
    let mut args = env::args().skip(1).peekable();
    match args.next().as_deref() {
        Some("vectors") => return vectors(),
        Some("-a") => (),
        _ => panic!("unexpected fixture"),
    }
    let name = args.next().unwrap();
    let bits = args
        .next_if(|s| s == "-l")
        .map(|_| args.next().unwrap().parse().unwrap());
    let mut label = if name == "blake2b" {
        "BLAKE2b".to_owned()
    } else {
        name.to_ascii_uppercase()
    };
    if let Some(n) = bits {
        label.push_str(&format!("-{n}"));
    }
    for path in args {
        let mut hash = bu_hash::new(&name, bits).unwrap();
        let mut file = File::open(&path).unwrap();
        let mut buffer = [0; 37];
        let mut size = 0;
        loop {
            let n = file.read(&mut buffer).unwrap();
            if n == 0 {
                break;
            }
            hash.update(&buffer[..n]);
            size += n;
        }
        hash.update(&[]);
        let digest = hash.finish();
        if matches!(name.as_str(), "crc" | "crc32b") {
            let crc = u32::from_be_bytes(digest.try_into().unwrap());
            println!("{crc} {size} {path}");
        } else {
            println!("{label} ({path}) = {}", hex(&digest));
        }
    }
}
