#![forbid(unsafe_code)]
use bu_dns::{decode, query};
fn main() {
    let mut q = query(7, b"m.", 15, true, false).unwrap();
    assert_eq!(&q[12..], b"\x01m\0\0\x0f\0\x01");
    q[2] = 0x85;
    q[7] = 1;
    q.extend_from_slice(b"\xc0\x0c\0\x0f\0\x01\0\0\0\x21\0\x04\0\x05\xc0\x0c");
    assert_eq!(decode(&q, 7, b"m.", 15).unwrap().records[0].data, b"5 m.");
    let end = q.len();
    q[end - 1] = (end - 2) as u8;
    assert!(decode(&q, 7, b"m.", 15).is_err());
}
