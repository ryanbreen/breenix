use super::*;
use std::os::unix::fs::symlink;

#[test]
fn dump_and_restore_binary_attribute() -> io::Result<()> {
    let path = std::env::temp_dir().join(format!("bu-xattr-{}-line\nend", std::process::id()));
    std::fs::File::create_new(&path)?;
    let key = b"user.test";
    native::set(&path, false, key, b"\xff\0")?;
    let mut dump = Vec::new();
    let mut request = Dump {
        absolute: true,
        values: true,
        encoding: Encoding::Hex,
        ..Default::default()
    };
    request.show(&path, &mut dump)?;
    assert!(dump.ends_with(b"line\\012end\nuser.test=0xff00\n\n"));
    native::remove(&path, false, key)?;
    assert!(restore(&dump[..], false, false)?);
    let mut out = Vec::new();
    request.only = true;
    request.show(&path, &mut out)?;
    assert_eq!(out, b"\xff\0");
    std::fs::remove_file(path)
}

#[test]
fn binary_values_and_dump_escapes() {
    let bytes = b"\0\xff\"\\\r\n";
    for encoding in [
        Encoding::Text,
        Encoding::Hex,
        Encoding::Base64,
        Encoding::Auto,
    ] {
        let mut encoded = Vec::new();
        encode(bytes, encoding, &mut encoded).unwrap();
        assert_eq!(decode(&encoded).unwrap(), bytes);
    }
    assert_eq!(decode(br#""a\000\"\\\012""#).unwrap(), b"a\0\"\\\n");
    assert_eq!(decode(b"0S/wA=").unwrap(), b"\xff\0");
    assert_eq!(decode(b"0XfF00").unwrap(), b"\xff\0");
    assert!(decode(b"0xbad").is_err());
    assert!(decode(b"0s%").is_err());
}

#[test]
fn physical_restore_stays_on_the_named_file() -> io::Result<()> {
    // The temporary directory can itself be reached through a symlink.
    let dir = std::env::temp_dir()
        .canonicalize()?
        .join(format!("bu-xattr-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let path = dir.join("data");
    let file = std::fs::File::create_new(&path)?;
    symlink(".", dir.join("alias"))?;
    symlink("data", dir.join("link"))?;
    let change = |path: &Path, value: &[u8]| physical_set(path, b"user.key", value);
    change(&path, b"original")?;
    assert!(change(&dir.join("alias/data"), b"wrong").is_err());
    assert!(change(&dir.join("link"), b"wrong").is_err());
    let mut buf = [0; 20];
    let n = native::get(&path, false, b"user.key", &mut buf)?;
    assert_eq!(&buf[..n], b"original");
    drop(file);
    std::fs::remove_dir_all(dir)
}

#[test]
fn relative_dump_quotes_empty_value() -> io::Result<()> {
    let name = format!("bu-empty-{}", std::process::id());
    let path = format!(".//{name}");
    std::fs::File::create_new(&path)?;
    native::set(Path::new(&path), false, b"user.empty", b"")?;
    let mut out = Vec::new();
    Dump {
        values: true,
        ..Default::default()
    }
    .show(Path::new(&path), &mut out)?;
    std::fs::remove_file(path)?;
    assert_eq!(
        out,
        format!("# file: {name}\nuser.empty=\"\"\n\n").as_bytes()
    );
    Ok(())
}

#[test]
fn restore_limits_even_ignored_lines() {
    let line = vec![b'#'; 6 * LIMIT];
    assert!(restore(&line[..], false, false).is_err());
}
