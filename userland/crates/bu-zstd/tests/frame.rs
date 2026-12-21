use bu_zstd::{decode, encode, is_unsupported};

#[test]
fn compressed_blocks_checksum_and_concatenation() {
    let input = b"\xffsome recurring text\n".repeat(19000);
    let mut frame = Vec::new();
    encode(&input[..], &mut frame, 3, true).unwrap();
    assert!(frame.len() < input.len() / 4);
    let mut out = Vec::new();
    decode([&frame[..], &frame[..]].concat().as_slice(), &mut out).unwrap();
    assert_eq!(out, input.repeat(2));
    *frame.last_mut().unwrap() ^= 1;
    assert!(decode(&frame[..], std::io::sink()).is_err());
}

#[test]
fn reject_truncated_or_impossible_blocks() {
    for bytes in [
        &b""[..],
        b"\x28\xb5\x2f\xfd\x20\x02\x11\0\0a",
        b"\x28\xb5\x2f\xfd\x20\x01\x07\0\0",
    ] {
        assert!(decode(bytes, std::io::sink()).is_err());
    }
}

#[test]
fn input_that_is_not_a_frame_is_an_unsupported_format() {
    let e = decode(&b"not zstd data\n"[..], std::io::sink()).unwrap_err();
    assert_eq!(e.to_string(), "unsupported format");
    assert!(is_unsupported(&e));
    // A damaged frame after a good one keeps the frame error.
    let mut two = Vec::new();
    encode(&b"a"[..], &mut two, 3, true).unwrap();
    two.extend(b"junk");
    let e = decode(&two[..], std::io::sink()).unwrap_err();
    assert_eq!(e.to_string(), "invalid Zstandard frame");
    assert!(!is_unsupported(&e));
}
