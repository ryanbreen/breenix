use basenc::{decode_base64, write_base64};

#[test]
fn checksum_fields_are_canonical_and_unwrapped() {
    for (bytes, field) in [
        (&b"\xff"[..], &b"/w=="[..]),
        (b"\xff\x00", b"/wA="),
        (b"\xfb\xff\x00", b"+/8A"),
        (&[0xff; 60], &[b'/'; 80]),
    ] {
        let mut output = Vec::new();
        write_base64(bytes, &mut output).unwrap();
        assert_eq!(output, field);
        assert_eq!(decode_base64(field).as_deref(), Some(bytes));
    }
    for field in [
        b"/w".as_slice(),
        b"/x==",
        b"/w==/w==",
        b"/w==\n",
        b"/\xff==",
    ] {
        assert_eq!(decode_base64(field), None);
    }
}
