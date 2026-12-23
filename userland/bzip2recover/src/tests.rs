use super::*;

/// Text that compresses to a few blocks at level 1.
fn text() -> Vec<u8> {
    (0..12_000u32)
        .flat_map(|i| format!("{} the quick brown fox\n", i * i % 9973).into_bytes())
        .collect()
}

fn blocks(data: &[u8]) -> Vec<Vec<u8>> {
    scan(data)
        .unwrap()
        .iter()
        .map(|block| {
            let mut bits = Bits::new(data);
            for _ in 0..block.start {
                bits.next().unwrap().unwrap();
            }
            let mut out = Vec::new();
            assert!(copy(&mut bits, block.end - block.start, &mut out).is_ok());
            out
        })
        .collect()
}

fn decode(data: &[u8]) -> Option<Vec<u8>> {
    let mut plain = Vec::new();
    bu_bzip2::decode(data, &mut plain, &mut bu_bzip2::Meter::default())
        .ok()
        .map(|_| plain)
}

#[test]
fn every_undamaged_block_decodes_by_itself() {
    let text = text();
    let mut packed = Vec::new();
    bu_bzip2::encode(&text[..], &mut packed, 1).unwrap();
    let whole = blocks(&packed);
    assert!(whole.len() > 2, "{}", whole.len());
    let parts: Vec<_> = whole.iter().map(|b| decode(b).unwrap()).collect();
    assert_eq!(parts.concat(), text);

    // Damage inside the second block costs that block alone.
    let first = scan(&packed[..]).unwrap()[1].start as usize / 8;
    packed[first + 200] ^= 0x55;
    let damaged: Vec<_> = blocks(&packed).iter().map(|b| decode(b)).collect();
    assert_eq!(damaged[1], None);
    assert_eq!(damaged[0].as_ref(), Some(&parts[0]));
    for (got, part) in damaged.iter().zip(&parts).skip(2) {
        assert_eq!(got.as_ref(), Some(part));
    }
}

/// bzip2recover 1.0.8, observed: 131 bits between two marks are a block, and
/// 130 are not.
#[test]
fn a_block_has_at_least_131_bits() {
    for (gap, found) in [(130, 0), (131, 1)] {
        let mut data = Vec::new();
        let mut packer = Packer {
            out: BufWriter::new(&mut data),
            byte: 0,
            used: 0,
        };
        packer.bits(BLOCK_MARK, MARK_BITS).unwrap();
        for _ in 0..gap {
            packer.bit(0).unwrap();
        }
        packer.bits(END_MARK, MARK_BITS).unwrap();
        packer.finish().unwrap();
        assert_eq!(scan(&data[..]).unwrap().len(), found, "{gap}");
    }
}

#[test]
fn blocks_go_beside_the_damaged_file() {
    for (file, name) in [
        ("a.bz2", "rec00012a.bz2"),
        ("d/e/a.tbz2", "d/e/rec00012a.tbz2.bz2"),
        ("/a", "/rec00012a.bz2"),
    ] {
        assert_eq!(target(OsStr::new(file), 12), name);
    }
}
