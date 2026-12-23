//! Damaged files that no captured case holds, because the diagnostic is our own.
use bu_elf::versions::{VERDEF, VERNEED, VERSYM};
use std::{fs, path::Path, process::Command};

#[test]
fn a_version_section_with_a_bad_link_is_an_error() {
    for kind in [VERSYM, VERDEF, VERNEED] {
        // A shared object with two section headers and no dynamic symbols.
        let mut file = [0u8; 192];
        file[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        file[16] = 3;
        file[18] = 183;
        file[20] = 1;
        file[40] = 64;
        file[52] = 64;
        file[58] = 64;
        file[60] = 2;
        file[132..136].copy_from_slice(&kind.to_le_bytes());
        // sh_link
        file[168] = 99;
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("link-{kind:x}"));
        fs::write(&path, file).unwrap();
        for options in ["-V", "-DV", "-Da"] {
            let done = Command::new(env!("CARGO_BIN_EXE_readelf"))
                .arg(options)
                .arg(&path)
                .output()
                .unwrap();
            let error = String::from_utf8(done.stderr).unwrap();
            assert_eq!(done.status.code(), Some(1), "{options} {kind:x}: {error}");
            assert!(error.contains("invalid ELF table"), "{options}: {error}");
        }
    }
}
