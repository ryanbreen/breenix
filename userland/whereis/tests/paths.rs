//! whereis resolves every supplied directory to its absolute path.
//! Check the captured paths with the fixture's actual absolute prefix.
use bu_case::{Fixture, Goldens, Suite};
use std::{fs, os::unix::ffi::OsStrExt, path::Path, process::Command};

#[test]
fn explicit_paths_and_masks() {
    let dir = std::env::temp_dir().join(format!("whereis-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let root = Path::new("tests/paths");
    Fixture::parse(include_str!("paths/fixtures/sample.json"))
        .unwrap()
        .materialize(&dir)
        .unwrap();
    let suite = Suite::parse(include_str!("paths/manifest.json")).unwrap();
    for case in suite.cases {
        let output = Command::new(env!("CARGO_BIN_EXE_whereis"))
            .args(&case.argv)
            .current_dir(&dir)
            .output()
            .unwrap();
        let golden = Goldens::for_case(root, &case).unwrap();
        let mut expected = Vec::new();
        let mut rest = golden.out.as_slice();
        while let Some(i) = rest.windows(6).position(|p| p == b"/work/") {
            expected.extend_from_slice(&rest[..i]);
            expected.extend_from_slice(dir.as_os_str().as_bytes());
            rest = &rest[i + 5..];
        }
        expected.extend_from_slice(rest);
        assert_eq!(output.stdout, expected, "{}", case.id);
        assert_eq!(output.stderr, golden.err);
        assert_eq!(output.status.code().unwrap().to_string(), golden.status);
    }
    fs::remove_dir_all(dir).unwrap();
}
