//! Exercise both record boundaries and byte order on the guest.
#![forbid(unsafe_code)]
use bu_netcfg::*;
fn main() {
    let r = Route::parse(b"en\xff 000200C0 010200C0 0003 0 7 33 00FFFFFF 0 0 0").unwrap();
    assert_eq!(r.dev, b"en\xff");
    assert_eq!(r.gateway.octets(), [192, 0, 2, 1]);
    assert_eq!(r.dest.prefix_len(), 24);
    assert!(Route::parse(b"en 0 0 1 0 7 0 00FF00FF 0 0 0").is_err());
    assert!(Device::parse(b"x: 1 2").is_err());
    let mut reply = [0; 36];
    reply[..4].copy_from_slice(&36u32.to_ne_bytes());
    reply[4] = 2;
    reply[8] = 1;
    reply[16..20].copy_from_slice(&(-17i32).to_ne_bytes());
    assert_eq!(ack(&reply).unwrap_err().raw_os_error(), Some(17));
    reply[8] = 2;
    assert_eq!(
        ack(&reply).unwrap_err().kind(),
        std::io::ErrorKind::InvalidData
    );
}
