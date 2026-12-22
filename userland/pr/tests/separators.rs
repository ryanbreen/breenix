//! Replays the suite's cases on the separators fixture: -s with -w and -W,
//! column positions from the indent, -W over -w, and blank runs, against the
//! goldens bcapture recorded.
use bu_case::{normalize_stderr, Fixture, Goldens, Suite};
use std::{fs, path::Path, process::Command};

#[test]
fn separated_columns_match_the_reference() {
    let suite_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("suite");
    let suite = Suite::parse(include_str!("../suite/manifest.json")).unwrap();
    let fixture = Fixture::parse(include_str!("../suite/fixtures/separators.json")).unwrap();
    let binary = Path::new(env!("CARGO_BIN_EXE_pr"));
    let mut failures = Vec::new();
    let mut checked = 0;
    for case in suite
        .cases
        .iter()
        .filter(|c| c.fixture.as_deref() == Some("separators"))
    {
        let dir = std::env::temp_dir().join(format!("pr-{}-{}", case.id, std::process::id()));
        fs::create_dir(&dir).unwrap();
        fixture.materialize(&dir).unwrap();
        let output = Command::new(binary)
            .args(&case.argv)
            .current_dir(&dir)
            .env_clear()
            .env("LC_ALL", "C.UTF-8")
            .env("TZ", "UTC")
            .output()
            .unwrap();
        fs::remove_dir_all(&dir).unwrap();
        let golden = Goldens::for_case(&suite_dir, case).unwrap();
        let got = (
            output.stdout.escape_ascii().to_string(),
            normalize_stderr(&output.stderr, binary),
            output.status.code().unwrap().to_string(),
        );
        let want = (golden.out.escape_ascii().to_string(), golden.err, golden.status);
        if got != want {
            failures.push(format!("{}: got {got:?}, reference {want:?}", case.id));
        }
        checked += 1;
    }
    assert_eq!(checked, 15);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
