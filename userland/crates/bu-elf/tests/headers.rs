use bu_elf::Elf;
#[test]
fn stripped_image_and_partial_section_table() {
    let mut b = [0u8; 128];
    b[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    b[16] = 2;
    b[18] = 62;
    b[20] = 1;
    b[52] = 64;
    assert!(Elf::parse(&b[..64]).unwrap().sections.is_empty());
    b[40] = 64;
    b[58] = 64;
    b[60] = 1;
    assert!(Elf::parse(&b[..127]).is_err());
    b[40..48].fill(255);
    assert!(Elf::parse(&b).is_err());
}
