use super::*;
#[test]
fn sizes_are_checked_before_open() {
    assert_eq!(size(b"2MiB"), Some(2097152));
    assert_eq!(size(b"2MB"), Some(2000000));
    assert_eq!(size(b"1.5K"), Some(1536));
    for bad in [b"8EiB".as_slice(), b"-1", b"1Kx", b"\xff", b""] {
        assert_eq!(size(bad), None);
    }
}
#[test]
fn dig_preserves_partial_blocks_and_is_coalesced() {
    let mut data = vec![0; 29];
    data[12] = 1;
    let mut punches = Vec::new();
    dig(&mut io::Cursor::new(data), 1, 29, 4, |start, len| {
        punches.push((start, len));
        Ok(())
    })
    .unwrap();
    assert_eq!(punches, [(4, 8), (16, 12)]);
}
