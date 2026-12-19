use bu_crypt::crypt;
#[test]
fn settings() {
    for bad in [
        "$1$abcdefgh",
        "$6$rounds=999$abc",
        "$5$rounds=1000000000$abc",
        "$6$",
        "$6$a:b",
        "$5$0123456789abcdefg",
    ] {
        assert!(crypt(b"input", bad).is_err());
    }
    assert!(crypt(&[7; 1025], "$5$abc").is_err());
    assert!(crypt(b"a\0b", "$6$abc").is_err());
}
