//! Private btest probe. Check each mask against its individual bits on the guest.
#![forbid(unsafe_code)]
use bu_inet::{parse_socket, socket_from_octets, Cidr};
use std::net::{IpAddr, Ipv4Addr};

fn main() {
    let v4 = Ipv4Addr::new(192, 0, 2, 173);
    for (ip, width) in [(IpAddr::V4(v4), 32), (IpAddr::V6(v4.to_ipv6_mapped()), 128)] {
        for prefix in 0..=width {
            let cidr = Cidr::new(ip, prefix).unwrap();
            let mask = match cidr.netmask() {
                IpAddr::V4(mask) => u128::from(mask.to_bits()),
                IpAddr::V6(mask) => mask.to_bits(),
            };
            assert_eq!(mask.count_ones(), u32::from(prefix));
            assert_eq!(
                mask.trailing_zeros().min(width.into()),
                u32::from(width - prefix)
            );
        }
    }
    let addr = socket_from_octets(&v4.octets(), [0x12, 0x34]).unwrap();
    assert_eq!(addr.port(), 0x1234);
    assert_eq!(parse_socket(format!("{v4}:4660").as_bytes()), Some(addr));
}
