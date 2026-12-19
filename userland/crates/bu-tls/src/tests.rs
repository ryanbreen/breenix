use super::*;

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}
#[test]
fn x25519_rfc7748() {
    let scalar = hex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
    assert_eq!(
        x25519_basepoint(&scalar.try_into().unwrap()).as_slice(),
        hex("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a")
    );
}

#[test]
fn hkdf_rfc5869_and_8448() {
    let prk = hmac(&(0..=12).collect::<Vec<_>>(), &[11; 22]);
    assert_eq!(
        prk.as_slice(),
        hex("077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5")
    );
    let early = hmac(&[0; 32], &[0; 32]);
    assert_eq!(
        derive(&early, b"derived", &[]).as_slice(),
        hex("6f2615a108c702c5678f54fc9dbab69716c076189c48250cebeac3576c3611ba")
    );
}
#[test]
fn gcm_sp800_38d() {
    let mut v = [0; 16];
    let cipher = Cipher::aes(&[0; 16]);
    let tag = cipher.seal(&[0; 12], &[], &mut v);
    assert_eq!(v.as_slice(), hex("0388dace60b6a392f328c2b971b2fe78"));
    assert_eq!(tag.as_slice(), hex("ab6e47d42cec13bdf53a67b21257bddf"));
}
#[test]
fn rfc8439_aead() {
    let mut v=b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.".to_vec();
    let cipher = Cipher::ChaCha(std::array::from_fn(|i| 128 + i as u8));
    let tag = cipher.seal(
        &[7, 0, 0, 0, 64, 65, 66, 67, 68, 69, 70, 71],
        &hex("50515253c0c1c2c3c4c5c6c7"),
        &mut v,
    );
    assert_eq!(tag.as_slice(), hex("1ae10b594f09e26a7e902ecbd0600691"));
}
#[test]
fn record_authentication() {
    for suite in [AES, CHACHA] {
        let mut frame = Vec::new();
        Traffic::new(suite, [7; 32])
            .send(&mut frame, 23, b"abc")
            .unwrap();
        let mut rx = Traffic::new(suite, [7; 32]);
        assert_eq!(
            rx.recv(&mut &frame[..], false).unwrap(),
            (23, b"abc".to_vec())
        );
        assert!(rx.recv(&mut &frame[..], false).is_err());
        *frame.last_mut().unwrap() ^= 1;
        assert!(Traffic::new(suite, [7; 32])
            .recv(&mut &frame[..], false)
            .is_err());
    }
}
