use super::*;

#[test]
fn currency_symbols_and_escaped_bytes_round_trip() {
    let source = b"LC_MONETARY\ncurrency_symbol \"<U20AC>\"\nEND LC_MONETARY\nLC_NUMERIC\ndecimal_point \",\"\nthousands_sep \"\xff\"\ngrouping 3;3\nEND LC_NUMERIC\n";
    let mut compiler = Compiler::new(Charset::parse("UTF-8").unwrap());
    let categories = compiler.parse(source, 0).unwrap();
    for big in [true, false] {
        let bytes = encode(&categories, big).unwrap();
        let saved = decode(&bytes).unwrap();
        assert_eq!(
            saved[b"LC_MONETARY".as_slice()][b"currency_symbol".as_slice()],
            "€".as_bytes()
        );
        assert_eq!(
            saved[b"LC_NUMERIC".as_slice()][b"thousands_sep".as_slice()],
            [255]
        );
        assert!(decode(&bytes[..bytes.len() - 1]).is_err());
    }
}

#[test]
fn mismatched_section_is_an_error() {
    let mut compiler = Compiler::new(Charset::parse("ASCII").unwrap());
    assert!(compiler.parse(b"LC_NUMERIC\nEND LC_MONETARY\n", 0).is_err());
}

#[cfg(not(target_os = "breenix"))]
#[test]
fn host_archive_is_private() {
    assert_ne!(
        Path::new(SYSTEM).join(ARCHIVE),
        Path::new("/usr/lib/locale/locale-archive")
    );
}

#[test]
fn oversized_locale_source_is_rejected() {
    let path = env::temp_dir().join(format!("locale-large-{}", std::process::id()));
    fs::File::create_new(&path)
        .unwrap()
        .set_len(64 * 1024 * 1024 + 1)
        .unwrap();
    let result = source(path.as_os_str(), "locales", "locale definition file");
    fs::remove_file(path).unwrap();
    assert!(result.is_err());
}
