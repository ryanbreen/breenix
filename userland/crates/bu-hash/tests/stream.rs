use bu_hash::new;

#[test]
fn lengths() {
    for (name, bits) in [
        ("sha3", 128),
        ("sha256", 256),
        ("blake2b", 7),
        ("blake2b", 520),
    ] {
        assert!(new(name, Some(bits)).is_none());
    }
    assert_eq!(new("blake2b", Some(8)).unwrap().finish().len(), 1);
}

// FIPS 180-4 padding spills into a second block at 56 and 112 bytes.
// NIST Secure Hash examples and RFC 6234 section 8.
#[test]
fn padding() {
    let mut short = new("sha1", None).unwrap();
    short.update(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq");
    assert_eq!(
        short.finish(),
        [
            0x84, 0x98, 0x3e, 0x44, 0x1c, 0x3b, 0xd2, 0x6e, 0xba, 0xae, 0x4a, 0xa1, 0xf9, 0x51,
            0x29, 0xe5, 0xe5, 0x46, 0x70, 0xf1
        ]
    );
    let mut long = new("sha384", None).unwrap();
    for start in b'a'..=b'n' {
        long.update(&(start..start + 8).collect::<Vec<_>>());
    }
    assert_eq!(
        long.finish(),
        [
            0x09, 0x33, 0x0c, 0x33, 0xf7, 0x11, 0x47, 0xe8, 0x3d, 0x19, 0x2f, 0xc7, 0x82, 0xcd,
            0x1b, 0x47, 0x53, 0x11, 0x1b, 0x17, 0x3b, 0x3b, 0x05, 0xd2, 0x2f, 0xa0, 0x80, 0x86,
            0xe3, 0xb0, 0xf7, 0x12, 0xfc, 0xc7, 0xc7, 0x1a, 0x55, 0x7e, 0x2d, 0xb9, 0x66, 0xc3,
            0xe9, 0xfa, 0x91, 0x74, 0x60, 0x39
        ]
    );
}

#[test]
fn million_a() {
    let mut hash = new("sha256", None).unwrap();
    for _ in 0..1000 {
        hash.update(&[b'a'; 1000]);
    }
    assert_eq!(
        hash.finish(),
        [
            0xcd, 0xc7, 0x6e, 0x5c, 0x99, 0x14, 0xfb, 0x92, 0x81, 0xa1, 0xc7, 0xe2, 0x84, 0xd7,
            0x3e, 0x67, 0xf1, 0x80, 0x9a, 0x48, 0xa4, 0x97, 0x20, 0x0e, 0x04, 0x6d, 0x39, 0xcc,
            0xc7, 0x11, 0x2c, 0xd0
        ]
    );
}

// NIST's SHA-512/256 example for "abc".
#[test]
fn truncated_sha512() {
    let mut hash = new("sha512-256", None).unwrap();
    hash.update(b"abc");
    let hex: String = hash.finish().iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(
        hex,
        "53048e2681941ef99b2e29b76b4c7dabe4c2d0c634fc6d46e0e2f13107e7af23"
    );
}
