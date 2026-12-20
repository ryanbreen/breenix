use super::*;

fn bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn tlv(tag: u8, contents: &[&[u8]]) -> Vec<u8> {
    let body = contents.concat();
    let mut out = vec![tag];
    match body.len() {
        n @ 0..=127 => out.push(n as u8),
        n @ 128..=255 => out.extend([129, n as u8]),
        n => {
            out.push(130);
            out.extend((n as u16).to_be_bytes());
        }
    }
    out.extend(body);
    out
}

fn certificate(key: &[u8], ca: bool, signature: &[u8]) -> Vec<u8> {
    let algorithm = bytes("300a06082a8648ce3d040302");
    let name = bytes("300c310a300806035504030c0141");
    let validity = tlv(48, &[b"\x17\r201201000000Z", b"\x17\r301201000000Z"]);
    let spki = tlv(
        48,
        &[
            &bytes(if key.len() == 97 {
                "301006072a8648ce3d020106052b81040022"
            } else {
                "301306072a8648ce3d020106082a8648ce3d030107"
            }),
            &tlv(3, &[&[0], key]),
        ],
    );
    let extension = if ca {
        bytes("300f0603551d130101ff040530030101ff")
    } else {
        bytes("300c0603551d1104053003820142")
    };
    let extensions = tlv(0xa3, &[&tlv(48, &[&extension])]);
    let tbs = tlv(
        48,
        &[
            &bytes("a003020102020101"),
            &algorithm,
            &name,
            &validity,
            &name,
            &spki,
            &extensions,
        ],
    );
    tlv(48, &[&tbs, &algorithm, &tlv(3, &[&[0], signature])])
}

// RFC 6979 A.2.5. Even with trust and identity checks disabled, the
// server must prove possession of its private key over the transcript.
#[test]
fn transcript_signature_is_mandatory() {
    let key=bytes("0460FED4BA255A9D31C961EB74C6356D68C049B8923B61FA6CE669622E60F29FB67903FE1008B8BC99A41AE9E95628BC64F2F1B20C2D7E9F5177A3C294D4462299");
    let sig=bytes("3046022100EFD48B2AACB6A8FD1140DD9CD45E81D69D2C877B56AAF991C34D0EA84EAF3716022100F7CB1C942D657C41D436C7A1B6E29F65F3E900DBB9AFF4064DC4AB2F843ACDA8");
    let chain = [certificate(&key, false, &sig)];
    verify(&chain, b"B", None, 0x403, b"sample", &sig).unwrap();
    assert!(verify(&chain, b"B", None, 0x403, b"other", &sig).is_err());
    assert!(verify(&chain, b"B", None, 0x804, b"sample", &sig).is_err());
    // The same key's SHA-384 signature is good for X.509, but scheme 0x0503
    // is only for P-384 keys (RFC 8446 section 4.2.3).
    let long = bytes("304402200EAFEA039B20E9B42309FB1D89E213057CBF973DC0CFC8F129EDDDC800EF771902204861F0491E6998B9455193E34E7B0D284DDD7149A74B95B9261F13ABDE940954");
    let leaf = Certificate::parse(&chain[0]).unwrap();
    assert!(leaf.key.verifies(Algorithm::Ec(384), b"sample", &long));
    assert!(verify(&chain, b"B", None, 0x503, b"sample", &long).is_err());
}

// RFC 6979 A.2.6. X.509 can use either digest with this issuer key,
// but TLS 1.3 binds CertificateVerify's digest to the named curve.
#[test]
fn p384_rfc6979() {
    let key = bytes(concat!(
        "04EC3A4E415B4E19A4568618029F427FA5DA9A8BC4AE92E02E06AAE5286B300C64DEF8F0EA9055866064A254515480BC13",
        "8015D9B72D7D57244EA8EF9AC0C621896708A59367F9DFB9F54CA84B3F1C9DB1288B231C3AE0D4FE7344FD2533264720"
    ));
    let sig = bytes(concat!(
        "306602310094EDBB92A5ECB8AAD4736E56C691916B3F88140666CE9FA73D64C4EA95AD133C81A648152E44ACF96E36DD1E80FABE46",
        "02310099EF4AEB15F178CEA1FE40DB2603138F130E740A19624526203B6351D0A3A94FA329C145786E679E7B82C71A38628AC8"
    ));
    let short = bytes(concat!(
        "3065023021B13D1E013C7FA1392D03C5F99AF8B30C570C6F98D4EA8E354B63A21D3DAA33BDE1E888E63355D92FA2B3C36D8FB2CD",
        "023100F3AA443FB107745BF4BD77CB3891674632068A10CA67E3D45DB2266FA7D1FEEBEFDC63ECCD1AC42EC0CB8668A4FA0AB0"
    ));
    let chain = [certificate(&key, false, &sig)];
    verify(&chain, b"B", None, 0x503, b"sample", &sig).unwrap();
    assert!(verify(&chain, b"B", None, 0x503, b"other", &sig).is_err());
    let leaf = Certificate::parse(&chain[0]).unwrap();
    assert!(leaf.key.verifies(Algorithm::Ec(256), b"sample", &short));
    assert!(verify(&chain, b"B", None, 0x403, b"sample", &short).is_err());
}

#[test]
fn wildcard_is_one_complete_label() {
    let suffix = [b"A".as_slice(), b"B"].join(&b'.');
    let pattern = [b"*.".as_slice(), &suffix].concat();
    assert!(matches_dns(
        &pattern,
        &[b"x.".as_slice(), &suffix.to_ascii_lowercase()].concat()
    ));
    assert!(!matches_dns(&pattern, &suffix));
    assert!(!matches_dns(
        &pattern,
        &[b"x.y.".as_slice(), &suffix].concat()
    ));
}

#[test]
fn issuer_key_and_name_and_validity_are_required() {
    let key=bytes("0460FED4BA255A9D31C961EB74C6356D68C049B8923B61FA6CE669622E60F29FB67903FE1008B8BC99A41AE9E95628BC64F2F1B20C2D7E9F5177A3C294D4462299");
    // Synthetic CA with public point G, d = k = 1 for this test only.
    // r = G.x, s = (SHA256(TBSCertificate) + r) mod n.
    let ca=bytes("046b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c2964fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5");
    let sig=bytes("304402206b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296022070e9703f4dd810cdebf8cb7f81623b92167846afc8cbce906e81c0fd0a4747e4");
    let raw = certificate(&key, false, &sig);
    let leaf = Certificate::parse(&raw).unwrap();
    assert!(leaf.matches(b"B"));
    assert!(!leaf.matches(b"A"));
    let roots = [certificate(&ca, true, &sig)];
    let now = 1_700_000_000;
    assert!(path(&leaf, &[], &roots, now));
    assert!(!path(&leaf, &[], &roots, leaf.end + 1));
    assert!(!path(&leaf, &roots, &[], now));
    assert!(!path(&leaf, &[], &[certificate(&key, true, &sig)], now));
    assert!(!path(&leaf, &[], &[certificate(&ca, false, &sig)], now));
}

// Published verification vectors from RFC 7520, figures 3, 11, 12, 18,
// and 19. The JWS signing inputs are ASCII bytes, including the dot.
#[test]
fn rsa_signatures_rfc7520() {
    let modulus = bytes(concat!(
        "9f810fb4038273d02591e4073f31d2b6001b82cedb4d92f050165d47cfcab8a3",
        "c41cb778ac7553793f8ef975768d1a2374d8712564c3bcd77b9ea43454489940",
        "7cff0099920a931a24c4414852ab29bdb0a95c0653f36c60e60bf90b6258dda5",
        "6f37047ba5c2d1d029af9c9d40bac7aa41c78a0dd1068add699e808fea011ea1",
        "441d8a4f7bb4e97be39f55f1ddd44e9c4ba335159703d4d34b603e65147a4f23",
        "d6d3c0996c75edee846a82d190ae10783c961cf0387aed2106d2d0555b6fd937",
        "fad5535387e0ff72ffbe78941402b0b822ea2a74b6058c1dabf9b34a76cb63b8",
        "7faa2c6847b8e2837fff91186e6b1c14911cf989a89092a81ce601ddacd3f9cf",
    ));
    let key = Key::Rsa(&modulus, 65537);
    let v15 = bytes(concat!(
        "3118dd925cbbffea133d34b70173f8d6240818a6bcd00d19993b95e4c11a1e8c",
        "675b67b9099e4d94ab5a8a7a0598a668a5d1ccd4ed94e26c3325d431f7dea2be",
        "9f37c6e825208ecf3438bce309c1f810e4a01c00efcd7ce615fe12ce09230983",
        "2c92b795f5916be5ed2f446796db98bfbe3a8984e1fea1d10faf0136dd6e48d0",
        "ab5024c90ede5a004eb1f305b52adf5e468e103e871269d9c75c5c67b7c22cf5",
        "4ce911157478f3d074bb96dc84bf75edf1c88ac368b19d8e5b8fc540216fa2f6",
        "69789cd54d76a6874653428b510484fe823e66798a277178b8e6439dde906562",
        "6eb21678d40c5ffdf7087bcbbd8a91fce28828ade7bbbe36d4e72d7c903aae0e",
    ));
    let pss = bytes(concat!(
        "72edb6781aa46032a02254e9cc35c6bda15fcfa586a33edf50371f4f49243b2e",
        "369a2021daac81ce4d7112c9e4d88a4debeb4f89de95ae494792ab06a83a8709",
        "d3fa3bc4d30797430c8b65955a3aff538b3e971b52b8625123316db5d4bddbd6",
        "5f383e503f1b8a245e40595fcf6f3319656c76234051ff199f23c4815167e38d",
        "9974daa254946606aad84577bc3ff8a343ba7c55dcf44d3af151e4f7966f1df6",
        "c867af695f253f089948ef000d977b3d8c969f1c044e5ac03cd3d2a2349faba2",
        "3f568237fdbf8cb01e41396a447b5f6bae1041252614002354a3db0728bbc61a",
        "34b9339c6c7e75d1ae8662625401f9968f067aa03e227caa3c0d833e5fbd846b",
    ));
    let payload = concat!(
        "SXTigJlzIGEgZGFuZ2Vyb3VzIGJ1c2luZXNzLCBGcm9kbywgZ29pbmcgb3V0IHlv",
        "dXIgZG9vci4gWW91IHN0ZXAgb250byB0aGUgcm9hZCwgYW5kIGlmIHlvdSBkb24n",
        "dCBrZWVwIHlvdXIgZmVldCwgdGhlcmXigJlzIG5vIGtub3dpbmcgd2hlcmUgeW91",
        "IG1pZ2h0IGJlIHN3ZXB0IG9mZiB0by4",
    );
    for (prefix, algorithm, signature) in [
        (
            "eyJhbGciOiJSUzI1NiIsImtpZCI6ImJpbGJvLmJhZ2dpbnNAaG9iYml0b24uZXhhbXBsZSJ9.",
            Algorithm::Pkcs1(256),
            v15,
        ),
        (
            "eyJhbGciOiJQUzM4NCIsImtpZCI6ImJpbGJvLmJhZ2dpbnNAaG9iYml0b24uZXhhbXBsZSJ9.",
            Algorithm::Pss(384),
            pss,
        ),
    ] {
        let mut message = [prefix, payload].concat().into_bytes();
        assert!(key.verifies(algorithm, &message, &signature));
        message[0] ^= 1;
        assert!(!key.verifies(algorithm, &message, &signature));
    }
}
