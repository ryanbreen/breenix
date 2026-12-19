#![forbid(unsafe_code)]
use bu_tftp::{decode, encode, request};
fn main() {
    assert_eq!(request(false, b"f", true).unwrap(), b"\0\x01f\0octet\0");
    assert!(request(true, b"a\0b", false).is_err());
    let mut input = vec![b'a'; 511];
    input.extend_from_slice(b"\n\r\xff");
    let wire = encode(&input);
    assert_eq!(&wire[511..], b"\r\n\r\0\xff");
    let mut cr = false;
    let mut out = decode(&wire[..512], &mut cr);
    out.extend(decode(&wire[512..], &mut cr));
    assert_eq!(out, input);
}
