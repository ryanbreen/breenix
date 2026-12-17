use bu_flate::{unzip, Work};
#[test]
fn zip_descriptor_and_directory_must_match_the_stream() {
    // APPNOTE 4.3.9 and 4.3.12. Change a compressed length byte,
    // first in the descriptor and then in the central directory.
    let seed = include_bytes!("../../../gzip/suite/inputs/classic.in");
    for (signature, offset) in [(b"PK\x07\x08", 8), (b"PK\x01\x02", 20)] {
        let mut bytes = seed.to_vec();
        let i = bytes.windows(4).position(|s| s == signature).unwrap() + offset;
        bytes[i] ^= 1;
        assert!(unzip(
            &mut bytes.as_slice(),
            &mut std::io::sink(),
            &mut Work::limited(50000)
        )
        .is_err());
    }
}
