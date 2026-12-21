use bu_zstd::{decode, encode};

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
