use bu_crc::{adler32, crc32, crc32_bzip2, crc64};

#[test]
fn published_checks_at_every_split() {
    // Cook, Catalogue of parametrised CRC algorithms, ISO-HDLC, BZIP2,
    // and XZ check values. Adler sums by RFC 1950 §2.2.
    let data = b"123456789";
    for pos in 0..=data.len() {
        let (a, b) = data.split_at(pos);
        assert_eq!(crc32(crc32(0, a), b), 0xcbf43926);
        assert_eq!(crc32_bzip2(crc32_bzip2(0, a), b), 0xfc891918);
        assert_eq!(crc64(crc64(0, a), b), 0x995dc9bbdf1939fa);
        assert_eq!(adler32(adler32(1, a), b), 0x091e01de);
    }
}

#[test]
fn slicing_and_delayed_reduction_match_single_bytes() {
    let data: Vec<_> = (0..12001).map(|i| (i * 91) as u8).collect();
    for size in 11994..=data.len() {
        let input = &data[..size];
        for (update, init) in [
            (crc32 as fn(u32, &[u8]) -> u32, 0),
            (crc32_bzip2, 0),
            (adler32, 1),
        ] {
            assert_eq!(update(init, input), input.chunks(1).fold(init, update));
        }
        assert_eq!(crc64(0, input), input.chunks(1).fold(0, crc64));
    }
}
