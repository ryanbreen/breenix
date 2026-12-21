use super::*;

#[test]
fn split_surrogate_and_illegal_byte() {
    let mut source = vec![0; 8190];
    source.extend([0x3d, 0xd8, 0x03, 0xde, 0xff, 0xdf]);
    let mut result = Vec::new();
    let mut cv = Converter::new("UTF-16LE", "UTF-8").unwrap();
    let err = cv.convert(&source[..], &mut result).unwrap_err();
    assert_eq!(err.to_string(), "illegal input sequence at position 8194");
    assert_eq!(&result[4095..], "😃".as_bytes());
}

#[test]
fn latin9_and_windows_have_distinct_euro_positions() {
    let mut cv = Converter::new("windows-1252", "ISO8859-15").unwrap();
    let mut result = Vec::new();
    cv.discard = true;
    cv.convert(&[0x80, 0x81, 0xc0][..], &mut result).unwrap();
    assert_eq!(result, [0xa4, 0xc0]);
}
