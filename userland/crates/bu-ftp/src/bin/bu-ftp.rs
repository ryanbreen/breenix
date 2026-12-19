#![forbid(unsafe_code)]
use bu_ftp::{ascii, passive_port, reply};
fn main() {
    let mut wire = &b"220-start\r\n123 abc\r\n220 ready\r\n213 7\r\n"[..];
    assert_eq!(
        reply(&mut wire, &mut std::io::sink()).unwrap(),
        b"220 ready"
    );
    assert_eq!(reply(&mut wire, &mut std::io::sink()).unwrap(), b"213 7");
    assert!(reply(&mut &b"220-open\r\n"[..], &mut std::io::sink()).is_err());
    assert_eq!(passive_port(b"229 data (!!!4321!)").unwrap(), 4321);
    assert_eq!(passive_port(b"227 data (1,2,3,4,5,6)").unwrap(), 1286);
    assert_eq!(passive_port(b"227 data 1,2,3,4,5,6.").unwrap(), 1286);
    assert!(passive_port(b"227 (1,2,3,4,256,0)").is_err());
    let mut local = vec![];
    ascii(
        std::io::BufReader::with_capacity(1, &b"a\r\nb\r\0\xff"[..]),
        &mut local,
        false,
    )
    .unwrap();
    assert_eq!(local, b"a\nb\r\xff");
    let mut encoded = vec![];
    ascii(&local[..], &mut encoded, true).unwrap();
    assert_eq!(encoded, b"a\r\nb\r\0\xff");
}
