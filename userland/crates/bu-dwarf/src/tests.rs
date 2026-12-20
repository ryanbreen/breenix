use super::*;

#[test]
fn sequence_boundaries_and_bad_lengths() {
    // A DWARF 4 sequence covering [0x40,0x44) on line 1 of src/a.c.
    let header=b"\x01\x01\x01\xfb\x0e\x0d\x00\x01\x01\x01\x01\x00\x00\x00\x01\x00\x00\x01src\0\0a.c\0\x01\0\0\0";
    let program = b"\0\x09\x02\x40\0\0\0\0\0\0\0\x01\x02\x04\0\x01\x01";
    let mut line = ((6 + header.len() + program.len()) as u32)
        .to_le_bytes()
        .to_vec();
    line.extend_from_slice(&4u16.to_le_bytes());
    line.extend_from_slice(&(header.len() as u32).to_le_bytes());
    line.extend_from_slice(header);
    line.extend_from_slice(program);
    let table = Debug::parse(|name| if name == b".debug_line" { &line } else { &[] });
    assert_eq!(table.frames(0x43)[0].file, b"src/a.c");
    assert!(table.frames(0x44).is_empty());
    for end in 0..line.len() {
        assert!(Debug::parse(|_| &line[..end]).frames(0x40).is_empty());
    }
}
