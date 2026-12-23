use super::*;

fn words(bytes: &mut Vec<u8>, values: &[u32]) {
    for value in values {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
}

#[test]
fn signed_offsets_and_relative_pc() {
    // SFrame v2, one AArch64 function with a signed return address.
    let mut data = vec![0xe2, 0xde, 2, 0, 2, 0, 0, 0];
    words(&mut data, &[1, 1, 5, 0, 20]);
    words(&mut data, &[(-32_i32) as u32, 16, 0, 1, 0]);
    data.extend_from_slice(&[4, 135, 32, 248, 240]);
    let mut out = Vec::new();
    sframe(b".sframe", &data, 64, Tool::Readelf, &mut out)
        .unwrap()
        .unwrap();
    assert!(out.ends_with(b"    0000000000000024  sp+32     c-16      c-8[s]       \n"));
    data.pop();
    assert!(
        sframe(b".sframe", &data, 64, Tool::Readelf, &mut Vec::new())
            .unwrap()
            .is_err()
    );
}

fn dictionary(types: &[u32]) -> Vec<u8> {
    // CTF v3 header with only types and strings.
    let mut bytes = vec![0xf2, 0xdf, 4, 2];
    bytes.resize(44, 0);
    words(&mut bytes, &[(types.len() * 4) as u32, 5]);
    words(&mut bytes, types);
    bytes.extend_from_slice(b"\0int\0");
    bytes
}

fn section(data: &[u8]) -> Ctf<'_> {
    Ctf {
        name: b".ctf",
        data,
        symbols: None,
        strings: None,
        parent: None,
    }
}

#[test]
fn pointer_to_variadic_function() {
    // CTF v3 type records for int, a function, and its pointer.
    let data = dictionary(&[
        1, 0x06000000, 4, 0x01000020, 0, 0x16000002, 1, 1, 0, 0, 0x0e000000, 2,
    ]);
    let mut out = Vec::new();
    ctf(&section(&data), Tool::Objdump, &mut out)
        .unwrap()
        .unwrap();
    assert!(String::from_utf8(out)
        .unwrap()
        .contains("0x3: (kind 3) int (*)(*) (int, ...)"));
}

#[test]
fn cyclic_pointer_is_rejected() {
    // CTF v3 pointer referring directly to itself.
    let data = dictionary(&[0, 0x0e000000, 1]);
    assert!(ctf(&section(&data), Tool::Readelf, &mut Vec::new())
        .unwrap()
        .is_err());
}
