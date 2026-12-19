use super::*;
#[test]
fn sizes_are_checked_before_open() {
    assert_eq!(size(b"2MiB"), Some(2097152));
    assert_eq!(size(b"2MB"), Some(2000000));
    assert_eq!(size(b"1.5K"), Some(1536));
    for bad in [b"8EiB".as_slice(), b"-1", b"1Kx", b"\xff", b""] {
        assert_eq!(size(bad), None);
    }
}
#[test]
fn dig_preserves_partial_blocks_and_is_coalesced() {
    let mut data = vec![0; 29];
    data[12] = 1;
    let mut punches = Vec::new();
    dig(
        &mut io::Cursor::new(data),
        1,
        29,
        4,
        |pos, hole| Ok(Some(if hole { 29 } else { pos })),
        |start, len| {
            punches.push((start, len));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(punches, [(4, 8), (16, 12)]);
}

#[cfg(any(target_os = "linux", target_os = "breenix"))]
#[test]
fn dig_skips_existing_holes() -> io::Result<()> {
    let path = std::env::temp_dir().join(format!("dig-{}", std::process::id()));
    let mut file = File::create_new(&path)?;
    std::fs::remove_file(path)?;
    let block = file.metadata()?.blksize();
    file.seek(SeekFrom::Start(4 * block))?;
    file.write_all(&vec![0; block as usize])?;
    file.set_len(10 * block)?;
    let mut punches = Vec::new();
    dig(
        &mut &file,
        0,
        10 * block,
        block,
        |at, hole| seek_extent(&file, at, hole),
        |start, len| {
            punches.push((start, len));
            Ok(())
        },
    )?;
    assert_eq!(punches, [(4 * block, block)]);
    Ok(())
}
