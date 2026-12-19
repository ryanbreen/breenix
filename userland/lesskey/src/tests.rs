use super::*;
#[test]
fn binary_roundtrip() {
    let src = b"\\ku forw-line\n\\377 quit\n#stop\n#line-edit\n^A home\n#env\nLESS = -i\n";
    let file = compile(src).unwrap();
    assert_eq!(compile(&decode(&file).unwrap()).unwrap(), file);
    for cut in 0..file.len() {
        assert!(decode(&file[..cut]).is_err());
    }
}

#[test]
fn env_escapes() {
    let file = compile(b"#env\nA = \\e[1;31m\nB = ^[[0m\n").unwrap();
    assert!(file.windows(7).any(|w| w == b"\x1b[1;31m"));
    assert!(file.windows(4).any(|w| w == b"\x1b[0m"));
}
