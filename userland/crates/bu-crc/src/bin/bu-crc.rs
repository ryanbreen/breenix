//! Suite adapter for cksum -a crc32b on the catalogue check string.
#![forbid(unsafe_code)]
use std::io::Read;
fn main() {
    let mut data = Vec::new();
    std::io::stdin().take(10).read_to_end(&mut data).unwrap();
    assert_eq!(data, b"123456789");
    // Cook's CRC catalogue and RFC 1950 §2.2.
    assert_eq!(bu_crc::crc32_bzip2(0, &data), 0xfc891918);
    assert_eq!(bu_crc::crc64(0, &data), 0x995dc9bbdf1939fa);
    assert_eq!(bu_crc::adler32(1, &data), 0x091e01de);
    println!("{} {}", bu_crc::crc32(0, &data), data.len());
}
