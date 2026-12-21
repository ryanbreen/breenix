use bu_elf::{versions::VERNEED, Elf, Section};

#[test]
fn needs_can_precede_both_auxiliary_arrays() {
    let mut data = [0u8; 64];
    for start in [0, 16] {
        data[start] = 1;
        data[start + 2] = 1;
        data[start + 8] = 32;
    }
    data[12] = 16;
    data[38] = 2;
    data[54] = 3;
    let mut header = [0u8; 64];
    header[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    header[20] = 1;
    header[52] = 64;
    let mut elf = Elf::parse(&header).unwrap();
    elf.sections = vec![
        Section {
            kind: 3,
            data: &[0],
            ..Section::default()
        },
        Section {
            kind: VERNEED,
            info: 2,
            data: &data,
            ..Section::default()
        },
    ];
    let versions = elf.versions().unwrap();
    assert_eq!(versions.needs[0].requirements[0].offset, 32);
    assert_eq!(versions.needs[1].requirements[0].index, 3);
}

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
