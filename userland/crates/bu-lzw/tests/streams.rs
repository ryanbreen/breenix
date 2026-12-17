#[test]
fn invalid_codes_and_short_headers() {
    // Seeded prefix mutations of the ncompress stream. A code above 255
    // cannot be the first symbol. Dictionary references must point back.
    let seed = include_bytes!("../../../uncompress/suite/inputs/bits12.in");
    for len in 0..3 {
        assert!(bu_lzw::decode(&mut &seed[..len], &mut Vec::new(), |_| Ok(())).is_err());
    }
    for bit in 0..8 {
        let mut data = seed[..10].to_vec();
        data[3] = 1 << bit;
        data[4] |= 1;
        assert!(bu_lzw::decode(&mut data.as_slice(), &mut Vec::new(), |_| Ok(())).is_err());
    }
}

#[test]
fn dictionary_reset_and_width_changes() {
    let mut data = &include_bytes!("../../../uncompress/suite/inputs/clear.in")[..];
    let mut output = Vec::new();
    let resets = bu_lzw::decode(&mut data, &mut output, |_| Ok(())).unwrap();
    assert!(resets > 0);
    assert_eq!(
        output.as_slice(),
        include_bytes!("../../../uncompress/suite/golden/clear.out")
    );
}
