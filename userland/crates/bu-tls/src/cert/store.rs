//! Image-supplied anchors. A directory can contain individual DER or PEM
//! files and concatenated PEM bundles (RFC 7468 §5). Follow ordinary links
//! to certificates, but never open a device or pipe as an anchor.
use std::fs;
use std::io::{self, Read};

fn decode(body: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut pending = 0u16;
    let mut bits = 0;
    let mut padding = 0;
    for &b in body {
        let word = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => {
                padding += 1;
                continue;
            }
            b if b.is_ascii_whitespace() => continue,
            _ => return None,
        };
        if padding != 0 {
            return None;
        }
        pending = (pending << 6) | u16::from(word);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((pending >> bits) as u8);
            pending &= (1 << bits) - 1;
        }
    }
    (pending == 0 && bits == 2 * padding && padding <= 2).then_some(out)
}

fn import(input: &[u8], anchors: &mut Vec<Vec<u8>>) {
    let mut insert = |raw: Vec<u8>| {
        if anchors.len() < 2048
            && super::Certificate::parse(&raw).is_some_and(|c| c.ca)
            && !anchors.contains(&raw)
        {
            anchors.push(raw);
        }
    };
    if input.first() == Some(&48) {
        let mut der = super::Der(input);
        while !der.0.is_empty() {
            let start = der.0;
            if der.seq().is_none() {
                break;
            }
            insert(start[..start.len() - der.0.len()].to_vec());
        }
        return;
    }
    let mut start = None;
    let mut offset = 0;
    for row in input.split_inclusive(|&b| b == b'\n') {
        match row.trim_ascii() {
            b"-----BEGIN CERTIFICATE-----" => start = Some(offset + row.len()),
            b"-----END CERTIFICATE-----" => {
                if let Some(raw) = start.take().and_then(|s| decode(&input[s..offset])) {
                    insert(raw);
                }
            }
            _ => {}
        }
        offset += row.len();
    }
}

pub(crate) fn anchors() -> io::Result<Vec<Vec<u8>>> {
    let directory = std::path::Path::new("/etc/ssl/certs");
    let result = load(directory);
    #[cfg(any(target_os = "breenix", target_os = "macos"))]
    if result.is_err() {
        let mut roots = Vec::new();
        #[cfg(target_os = "breenix")]
        if !directory.try_exists()? {
            import(
                include_bytes!("../../../../../libs/libbreenix/src/x509/ca-certificates.der"),
                &mut roots,
            );
        }
        #[cfg(target_os = "macos")]
        {
            let mut pem = Vec::new();
            fs::File::open("/etc/ssl/cert.pem")?
                .take(8 * 1024 * 1024)
                .read_to_end(&mut pem)?;
            import(&pem, &mut roots);
        }
        if !roots.is_empty() {
            return Ok(roots);
        }
    }
    result
}

fn load(directory: &std::path::Path) -> io::Result<Vec<Vec<u8>>> {
    let mut roots = Vec::new();
    let mut budget = 8 * 1024 * 1024;
    if let Ok(entries) = fs::read_dir(directory) {
        for entry in entries.take(4096).flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Ok(file) = fs::File::open(path) else {
                continue;
            };
            let mut raw = Vec::new();
            let read = file.take(budget).read_to_end(&mut raw);
            budget -= raw.len() as u64;
            if read.is_ok() {
                import(&raw, &mut roots);
            }
            if budget == 0 {
                break;
            }
        }
    }
    if roots.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no usable trust anchors in /etc/ssl/certs",
        ));
    }
    Ok(roots)
}

#[test]
fn empty_store_explains_refusal() {
    let path = std::env::temp_dir().join(format!("bu-tls-empty-{}", std::process::id()));
    fs::create_dir(&path).unwrap();
    let result = load(&path);
    fs::remove_dir(path).unwrap();
    assert_eq!(
        result.unwrap_err().to_string(),
        "no usable trust anchors in /etc/ssl/certs"
    );
}

#[test]
fn bundled_anchors() {
    let mut roots = Vec::new();
    import(
        include_bytes!("../../../../../libs/libbreenix/src/x509/ca-certificates.der"),
        &mut roots,
    );
    let count = |size| {
        roots
            .iter()
            .filter_map(|der| super::Certificate::parse(der))
            .filter(|root| matches!(root.key, super::Key::Ec(key) if key.len() == size))
            .count()
    };
    // Update the counts with the bundle. A root that fails to load is an
    // unsupported key, and sites below it would stop working.
    assert_eq!((roots.len(), count(97)), (144, 39));
}
