use super::*;

#[test]
fn case_sensitive_ranges_and_partial_selection() {
    let mut opt = Options::default();
    assert_eq!(
        opt.names(b"Ranges,unknown,line"),
        Err("Unrecognized debug option 'unknown,line'".to_owned())
    );
    assert!(opt.has(b'R') && opt.has(b'l') && !opt.has(b'r'));
    assert_eq!(opt.names(b"ranges"), Ok(()));
    assert!(opt.has(b'r'));
}

#[test]
fn expression_reads_signed_offset_and_nested_register() {
    // DWARF 5 §2.5. An entry value is a separate expression.
    let mut bytes = Vec::new();
    assert!(expr::dump(
        &[0x91, 0x78, 0xa3, 1, 0x56],
        &info::Unit::default(),
        62,
        &mut bytes,
        0
    )
    .is_ok());
    assert_eq!(
        bytes,
        b"DW_OP_fbreg: -8; DW_OP_entry_value: (DW_OP_reg6 (rbp))"
    );
}

#[test]
fn truncated_unit_does_not_hide_next_section() -> io::Result<()> {
    let object = Object {
        origin: None,
        sections: vec![
            Section {
                name: b".debug_info",
                data: Cow::Borrowed(&[32, 0, 0, 0, 5, 0]),
                addr: 0,
                relocated: false,
            },
            Section {
                name: b".gnu_debuglink",
                data: Cow::Borrowed(b"sym\0\x78\x56\x34\x12"),
                addr: 0,
                relocated: false,
            },
        ],
        machine: 183,
        relocatable: true,
    };
    let mut opt = Options::default();
    opt.all();
    let mut bytes = Vec::new();
    let mut warnings = Vec::new();
    report(&object, &opt, Tool::Readelf, &mut bytes, &mut |s| {
        warnings.push(s.to_owned())
    })?;
    assert_eq!(warnings.len(), 1);
    assert!(bytes.ends_with(b"  Separate debug info file: sym\n  CRC value: 0x12345678\n\n"));
    Ok(())
}
