use super::*;

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}
#[test]
fn x25519_rfc7748() {
    assert!(shared_x25519(&[7; 32], &[0; 32]).is_err());
    let scalar = hex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
    assert_eq!(
        x25519_basepoint(&scalar.try_into().unwrap()).as_slice(),
        hex("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a")
    );
}

fn hello_with_share(share: &[u8]) -> Vec<u8> {
    let mut hello = vec![3, 3];
    hello.extend([0; 32]);
    hello.extend([0, 19, 1, 0]);
    let mut extensions = extension(43, &[3, 4]);
    extensions.extend(extension(51, share));
    hello.extend(sized(2, &extensions));
    hello
}

#[test]
fn p256_rfc5903() {
    // RFC 5903 section 8.1, encoded per RFC 8446 section 4.2.8.2.
    let mut peer = hex(concat!(
        "04D12DFB5289C8D4F81208B70270398C342296970A0BCCB74C736FC7554494BF63",
        "56FBF3CA366CC23E8157854C13C58D6AAC23F046ADA30F8353E74F33039872AB"
    ));
    let offer = |key: &[u8]| hello_with_share(&extension(23, key));
    let mut seed = [0; 48];
    // The extra-bits mapping adds one after reduction.
    seed[16..].copy_from_slice(&hex(
        "C88F01F510D9AC3F70A292DAA2316DE544E9AAB8AFE84049C62A9C57862D1432",
    ));
    let secret = ec::Secret::new(seed);
    assert_eq!(
        secret.public().as_slice(),
        hex(concat!(
            "04DAD0B65394221CF9B051E1FECA5787D098DFE637FC90B9EF945D0C3772581180",
            "5271A0461CDB8252D61F1C456FA3E59AB1F45B33ACCF5F58389E0577B8990BB3"
        ))
    );
    let (_, Share::P256(point)) = server_hello(&offer(&peer)).unwrap() else {
        panic!("wrong key share");
    };
    assert_eq!(
        secret.shared(point).as_slice(),
        hex("D6840F6B42F6EDAFD13116E0E12565202FEF8E9ECE7DCE03812464D04B9442DE")
    );
    let mut invalid = peer.clone();
    invalid[0] = 2;
    assert!(server_hello(&offer(&invalid)).is_err());
    invalid[0] = 4;
    invalid[1..33].fill(255);
    assert!(server_hello(&offer(&invalid)).is_err());
    peer[64] ^= 1;
    assert!(server_hello(&offer(&peer)).is_err());
    assert!(server_hello(&offer(&[0])).is_err());
    let mut retry = hello_with_share(&[0, 24]);
    retry[2..34].copy_from_slice(&hex(
        "CF21AD74E59A6111BE1D8C021E65B891C2A211167ABB8C5E079E09E2C8A8339C",
    ));
    assert!(server_hello(&retry).is_err());
}

#[test]
fn retry_request_rules() {
    let request = |extensions: &[(u16, &[u8])]| {
        let mut hello = vec![3, 3];
        hello.extend(RETRY);
        hello.extend([0, 19, 1, 0]);
        let list: Vec<u8> = extensions
            .iter()
            .flat_map(|(kind, value)| extension(*kind, value))
            .collect();
        hello.extend(sized(2, &list));
        hello
    };
    let version = (43, [3, 4].as_slice());
    let cookie = (44, [0, 2, 7, 8].as_slice());
    assert_eq!(
        retry_request(&request(&[version, cookie])).unwrap(),
        Some((AES, cookie.1))
    );
    for bad in [
        // The next ClientHello would be the same.
        vec![version],
        vec![cookie],
        // Both groups already have a share.
        vec![version, (51, &[0, 23])],
        vec![version, cookie, (51, &[0, 24])],
        vec![version, cookie, cookie],
        vec![version, (44, &[0, 0])],
        vec![version, (44, &[0, 1, 7, 8])],
        vec![version, cookie, (0, &[])],
    ] {
        assert!(retry_request(&request(&bad)).is_err(), "{bad:?}");
    }
    // A second request is refused where a ServerHello is required.
    assert!(server_hello(&request(&[version, cookie])).is_err());
    assert!(retry_request(&hello_with_share(&[0, 23]))
        .unwrap()
        .is_none());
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

#[test]
fn only_the_named_authority_counts() {
    use crate::{Authorities, Client};
    let connect = |roots: Option<&[u8]>| {
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let _ = fixture::serve(listener.accept().unwrap().0);
        });
        let stream = std::net::TcpStream::connect(address).unwrap();
        let result = match roots {
            Some(text) => {
                let roots = Authorities::read(text).unwrap();
                Client::connect_trusting(stream, b"127.0.0.1", &roots).map(drop)
            }
            None => Client::connect(stream, b"127.0.0.1", true).map(drop),
        };
        server.join().unwrap();
        result.is_ok()
    };
    let own = fixture::identity();
    assert!(connect(Some(&own)));
    assert!(!connect(None));
    // The same name with another key: the point that mirrors the generator.
    let other = hex("b01cbd1c01e58065711814b583f061e9d431cca994cea1313449bf97c840ae0a");
    let mut stranger = own.clone();
    let at = own
        .windows(32)
        .position(|w| w[..4] == [0x4f, 0xe3, 0x42, 0xe2]);
    let at = at.unwrap();
    stranger[at..at + 32].copy_from_slice(&other);
    assert!(!connect(Some(&stranger)));
    assert!(Authorities::read(b"no certificate").is_none());
}
