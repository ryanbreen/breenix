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
