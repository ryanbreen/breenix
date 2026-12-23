use super::*;

fn header(properties: u8, dictionary: u32, plain: u64) -> [u8; HEADER] {
    let mut bytes = [properties; HEADER];
    bytes[1..5].copy_from_slice(&dictionary.to_le_bytes());
    bytes[5..].copy_from_slice(&plain.to_le_bytes());
    bytes
}

/// Sizes at the edges of the rounding, which no sample file reaches.
#[test]
fn sizes_round_to_the_nearest_mib() {
    for (dictionary, plain, sizes) in [
        (0, 0, "0 MB (0 bytes)|0 MB (2^0 bytes)"),
        (524_287, 524_288, "1 MB (524288 bytes)|0 MB (2^18 bytes)"),
        (
            u32::MAX,
            u64::MAX - 1,
            "17592186044416 MB (18446744073709551614 bytes)|4096 MB (2^31 bytes)",
        ),
    ] {
        let mut out = Vec::new();
        let header = Header::parse(header(0x5d, dictionary, plain)).unwrap();
        header.write(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        let shown: Vec<_> = text.lines().take(2).map(|l| l[31..].to_owned()).collect();
        assert_eq!(shown.join("|"), sizes);
    }
}

#[test]
fn settings_xz_does_not_read_are_refused() {
    // (pb * 5 + lp) * 9 + lc, with lc + lp of 4 and 5, and with pb of 5.
    for (properties, good) in [(9 + 3, true), (9 + 4, false), (4 * 45, true), (225, false)] {
        let parsed = Header::parse(header(properties, 1 << 16, 1));
        assert_eq!(parsed.is_some(), good, "{properties}");
    }
}
