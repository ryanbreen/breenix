//! Replays the suite's crlf cases: --strip-trailing-cr on CRLF inputs, in
//! merge, ed, and report modes, against the goldens bcapture recorded.
use bu_case::{Fixture, Goldens, Suite};
use std::{fs, path::Path, process::Command};

#[test]
fn strip_trailing_cr_matches_the_reference_on_crlf_inputs() {
    let suite_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("suite");
    let suite = Suite::parse(include_str!("../suite/manifest.json")).unwrap();
    let mut checked = 0;
    for case in suite.cases.iter().filter(|c| c.id.starts_with("crlf")) {
        let dir = std::env::temp_dir().join(format!("diff3-{}-{}", case.id, std::process::id()));
        fs::create_dir(&dir).unwrap();
        let fixture = suite_dir
            .join("fixtures")
            .join(format!("{}.json", case.fixture.as_deref().unwrap()));
        Fixture::parse(&fs::read_to_string(fixture).unwrap())
            .unwrap()
            .materialize(&dir)
            .unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_diff3"))
            .args(&case.argv)
            .current_dir(&dir)
            .env_clear()
            .env("LC_ALL", "C.UTF-8")
            .env("TZ", "UTC")
            .output()
            .unwrap();
        fs::remove_dir_all(&dir).unwrap();
        let golden = Goldens::for_case(&suite_dir, case).unwrap();
        assert_eq!(
            output.stdout.escape_ascii().to_string(),
            golden.out.escape_ascii().to_string(),
            "{}",
            case.id
        );
        assert_eq!(output.stderr, golden.err, "{}", case.id);
        assert_eq!(output.status.code().unwrap().to_string(), golden.status, "{}", case.id);
        checked += 1;
    }
    assert_eq!(checked, 4);
}
