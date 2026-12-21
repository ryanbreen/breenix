//! The committed batteries: every header matches its steps, every battery has
//! goldens, and coverage.tsv is what `battery --coverage` generates today.
use battery::{coverage, record, script::Script};
use std::{fs, path::PathBuf};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn batteries() -> Vec<(PathBuf, Script)> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(root().join("batteries"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.join("battery.sh").is_file())
        .collect();
    dirs.sort();
    assert!(dirs.len() >= 3, "{dirs:?}");
    dirs.into_iter()
        .map(|dir| {
            let script = Script::parse(&fs::read(dir.join("battery.sh")).unwrap()).unwrap();
            (dir, script)
        })
        .collect()
}

#[test]
fn headers_match_steps_and_goldens_exist() {
    for (dir, script) in batteries() {
        assert_eq!(script.check(), Ok(()), "{}", dir.display());
        let steps = record::parse(&fs::read(dir.join("golden/records")).unwrap()).unwrap();
        assert_eq!(steps.len(), script.steps.len(), "{}", dir.display());
        let oracle = fs::read_to_string(dir.join("golden/ORACLE")).unwrap();
        for name in script.commands.iter().chain(["sh".to_owned()].iter()) {
            assert!(
                oracle.lines().any(|row| row.split('\t').next() == Some(name)),
                "{}: no ORACLE row for {name}",
                dir.display()
            );
        }
    }
}

#[test]
fn coverage_table_is_current() {
    let inventory = fs::read_to_string(root().join("../tools/breplay/options.tsv")).unwrap();
    let scripts: Vec<Script> = batteries().into_iter().map(|(_, s)| s).collect();
    let expected = coverage::table(&inventory, &scripts).unwrap();
    let committed = fs::read_to_string(root().join("batteries/coverage.tsv")).unwrap();
    assert!(
        committed == expected,
        "userland/batteries/coverage.tsv is stale; regenerate it with \
         battery --coverage=tools/breplay/options.tsv userland/batteries/*/"
    );
}
