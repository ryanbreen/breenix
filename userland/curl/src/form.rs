//! The multipart/form-data body (RFC 7578) of -F and --form-string.
use super::*;

const MISUSED: Error = (2, "option -F: is badly used here");
const UNREADABLE: Error = (26, "Failed to open/read local data from file/application");

#[derive(Default)]
struct Part {
    file: Option<Vec<u8>>,
    kind: Option<Vec<u8>>,
    headers: Vec<Vec<u8>>,
    bytes: Vec<u8>,
}

/// The form that the options describe, or None without any.
pub(crate) fn build(opts: &Options) -> Result<Option<Payload>> {
    let mut body = Vec::new();
    let boundary = boundary()?;
    for o in &opts.0.options {
        let raw = match (o.name, o.value) {
            ("form" | "form-string", Some(value)) => value.as_bytes(),
            _ => continue,
        };
        let (name, content) = split(raw, b'=');
        if !raw.contains(&b'=') {
            return Err(MISUSED);
        }
        let mut parts = if o.name == "form" {
            parse(content)?
        } else {
            vec![Part {
                bytes: content.to_vec(),
                ..Part::default()
            }]
        };
        let mut disposition = b"form-data".to_vec();
        if !name.is_empty() {
            attribute(&mut disposition, b"name", name);
        }
        if parts.len() > 1 {
            // Several files under one name are a part of parts.
            let inner = self::boundary()?;
            let mut mixed = Vec::new();
            for part in &parts {
                write(&mut mixed, &inner, b"attachment", part);
            }
            finish(&mut mixed, &inner);
            parts = vec![Part {
                kind: Some([b"multipart/mixed; boundary=", &inner[..]].concat()),
                bytes: mixed,
                ..Part::default()
            }];
        }
        for part in &parts {
            write(&mut body, &boundary, &disposition, part);
        }
    }
    if body.is_empty() {
        return Ok(None);
    }
    finish(&mut body, &boundary);
    Ok(Some(Payload {
        bytes: body,
        kind: Some([b"multipart/form-data; boundary=", &boundary[..]].concat()),
    }))
}

/// A line that no file is likely to hold: 131 random bits.
fn boundary() -> Result<Vec<u8>> {
    const LETTERS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut random = [0; 22];
    if bu_sys::random_bytes(&mut random).ok() != Some(random.len()) {
        return Err((2, "cannot read random bytes"));
    }
    let letters = random.map(|b| LETTERS[usize::from(b) % LETTERS.len()]);
    Ok([&b"------------------------"[..], &letters].concat())
}

fn attribute(line: &mut Vec<u8>, key: &[u8], value: &[u8]) {
    line.extend([b"; ", key, b"=\""].concat());
    for &b in value {
        match b {
            b'"' => line.extend(b"%22"),
            b'\r' => line.extend(b"%0D"),
            b'\n' => line.extend(b"%0A"),
            _ => line.push(b),
        }
    }
    line.push(b'"');
}
fn write(out: &mut Vec<u8>, boundary: &[u8], disposition: &[u8], part: &Part) {
    let mut line = disposition.to_vec();
    if let Some(name) = &part.file {
        attribute(&mut line, b"filename", name);
    }
    out.extend(
        [
            b"--",
            boundary,
            b"\r\nContent-Disposition: ",
            &line,
            b"\r\n",
        ]
        .concat(),
    );
    if let Some(kind) = &part.kind {
        out.extend([b"Content-Type: ", &kind[..], b"\r\n"].concat());
    }
    for header in &part.headers {
        out.extend([header, &b"\r\n"[..]].concat());
    }
    out.extend([b"\r\n", &part.bytes[..], b"\r\n"].concat());
}
fn finish(out: &mut Vec<u8>, boundary: &[u8]) {
    out.extend([b"--", boundary, b"--\r\n"].concat());
}

/// What follows "NAME=": @FILES, <FILE, or the value itself.
fn parse(content: &[u8]) -> Result<Vec<Part>> {
    let load = |path: &[u8]| super::read(path).map_err(|_| UNREADABLE);
    if let Some(mut rest) = content.strip_prefix(b"@") {
        let mut parts = Vec::new();
        loop {
            let path = word(&mut rest, b";,");
            let mut part = Part {
                bytes: load(&path)?,
                ..Part::default()
            };
            attributes(&mut rest, b";,", &mut part)?;
            let base = path.rsplit(|b| *b == b'/').next().unwrap_or_default();
            let name = part.file.get_or_insert_with(|| base.to_vec());
            if part.kind.is_none() && path != b"-" {
                part.kind = Some(guess(name).to_vec());
            }
            parts.push(part);
            match rest.strip_prefix(b",") {
                Some(more) => rest = more,
                None => return Ok(parts),
            }
        }
    }
    let mut part = Part::default();
    let mut rest = content.strip_prefix(b"<").unwrap_or(content);
    if rest.starts_with(b"(") && rest.len() == content.len() {
        // Parts of parts that the user builds are not supported.
        return Err(MISUSED);
    }
    let value = word(&mut rest, b";");
    part.bytes = if content.starts_with(b"<") {
        load(&value)?
    } else {
        value
    };
    attributes(&mut rest, b";", &mut part)?;
    Ok(vec![part])
}

/// A quoted word, or the trimmed text before any of the `stops`.
fn word(rest: &mut &[u8], stops: &[u8]) -> Vec<u8> {
    *rest = rest.trim_ascii_start();
    let stop = |text: &[u8]| {
        let end = text.iter().position(|b| stops.contains(b));
        end.unwrap_or(text.len())
    };
    let mut quoted = rest.strip_prefix(b"\"").unwrap_or_default();
    let mut out = Vec::new();
    while let Some((&byte, tail)) = quoted.split_first() {
        quoted = tail;
        match (byte, tail.first()) {
            (b'"', _) => {
                *rest = &tail[stop(tail)..];
                return out;
            }
            (b'\\', Some(&next @ (b'"' | b'\\'))) => {
                out.push(next);
                quoted = &tail[1..];
            }
            _ => out.push(byte),
        }
    }
    let (text, tail) = rest.split_at(stop(rest));
    *rest = tail;
    text.trim_ascii_end().to_vec()
}

fn key(text: &[u8]) -> Vec<u8> {
    split(text, b'=').0.trim_ascii().to_ascii_lowercase()
}
fn known(text: &[u8]) -> bool {
    matches!(
        &key(text)[..],
        b"type" | b"filename" | b"headers" | b"encoder"
    )
}
fn attributes(rest: &mut &[u8], stops: &[u8], part: &mut Part) -> Result<()> {
    while let Some(more) = rest.strip_prefix(b";") {
        if !known(more) {
            *rest = more;
            word(rest, stops);
            continue;
        }
        *rest = split(more, b'=').1;
        match &key(more)[..] {
            b"type" => {
                let mut kind = word(rest, stops);
                // A media type has parameters of its own.
                while let Some(more) = rest.strip_prefix(b";").filter(|m| !known(m)) {
                    let end = more.iter().position(|b| stops.contains(b));
                    let (parameter, tail) = more.split_at(end.unwrap_or(more.len()));
                    kind.extend([b";", parameter].concat());
                    *rest = tail;
                }
                part.kind = Some(kind.trim_ascii_end().to_vec());
            }
            b"filename" => part.file = Some(word(rest, stops)),
            b"headers" => {
                let value = word(rest, stops);
                match value.strip_prefix(b"@").or(value.strip_prefix(b"<")) {
                    Some(path) => part.headers.extend(
                        super::read(path)
                            .map_err(|_| UNREADABLE)?
                            .split(|b| *b == b'\n')
                            .map(|line| line.trim_ascii().to_vec())
                            .filter(|line| !line.is_empty() && !line.starts_with(b"#")),
                    ),
                    None => part.headers.push(value),
                }
            }
            _ => return Err((2, "option -F: encoders are unsupported")),
        }
    }
    // Nothing the user quotes can end a field early.
    let control = |line: &Vec<u8>| line.iter().any(|b| b.is_ascii_control() && *b != b'\t');
    if part.kind.iter().chain(&part.headers).any(control) {
        return Err(MISUSED);
    }
    Ok(())
}

fn guess(name: &[u8]) -> &'static [u8] {
    let extension = name.rsplit(|b| *b == b'.').next().unwrap_or_default();
    match &extension.to_ascii_lowercase()[..] {
        _ if extension.len() == name.len() => b"application/octet-stream",
        b"gif" => b"image/gif",
        b"jpg" | b"jpeg" => b"image/jpeg",
        b"png" => b"image/png",
        b"svg" => b"image/svg+xml",
        b"txt" => b"text/plain",
        b"htm" | b"html" => b"text/html",
        b"pdf" => b"application/pdf",
        b"xml" => b"application/xml",
        _ => b"application/octet-stream",
    }
}

#[test]
fn values_and_attributes() {
    // What the reference sends for each of these.
    for (content, kind, file, bytes) in [
        (
            "x;type=text/plain; charset=utf-8",
            "text/plain; charset=utf-8",
            "",
            "x",
        ),
        ("x;type=a/b;foo=1;filename=z", "a/b;foo=1", "z", "x"),
        (" pad  ", "", "", "pad"),
        ("\"q;\\\"z\" tail;type=a/b", "a/b", "", "q;\"z"),
        ("\"unclosed", "", "", "\"unclosed"),
        ("x;other=1", "", "", "x"),
    ] {
        let part = &parse(content.as_bytes()).unwrap()[0];
        assert_eq!(part.bytes, bytes.as_bytes(), "{content}");
        assert_eq!(part.kind.as_deref().unwrap_or_default(), kind.as_bytes());
        assert_eq!(part.file.as_deref().unwrap_or_default(), file.as_bytes());
    }
    assert!(parse(b"x;headers=\"A: 1\r\nB: 2\"").is_err());
}
