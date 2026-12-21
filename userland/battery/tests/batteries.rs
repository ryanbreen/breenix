//! The committed batteries: each header matches its steps, each battery has
//! goldens, and coverage.tsv is what `battery --coverage` generates today.
use battery::{coverage, record, script::Script};
use std::{fs, path::PathBuf, process::ExitCode};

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
            let script = Script::load(&dir).unwrap();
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

/// `battery --check` on a scratch battery: the header must name the
/// command that `find -exec` runs, and a step whose command runs a command
/// chosen at run time is a runner error (exit 2).
#[test]
fn check_credits_wrapped_commands_and_refuses_unnamed_ones() {
    let scratch = std::env::temp_dir().join(format!("battery-check-{}", std::process::id()));
    let check = |name: &str, header: &[&str], step: &str| {
        let dir = scratch.join(name);
        fs::create_dir_all(dir.join("input")).unwrap();
        let header: String = header.iter().map(|c| format!("#   {c}\n")).collect();
        fs::write(
            dir.join("battery.sh"),
            format!("# battery: {name}. One step.\n# commands:\n{header}# end\n{step}\n"),
        )
        .unwrap();
        battery::main(["battery".into(), "--check".into(), dir.into_os_string()])
    };
    let exec = "find . -name x -exec sed -n 1p {} +";
    let results = [
        check("only-find", &["find"], exec),
        check("find-and-sed", &["find", "sed"], exec),
        check("awk-system", &["awk"], "awk 'BEGIN { system(\"date\") }'"),
        check("sort-compress", &["sort"], "sort --compress-program=gzip x"),
    ];
    fs::remove_dir_all(&scratch).unwrap();
    assert_eq!(results, [ExitCode::from(1), ExitCode::SUCCESS, ExitCode::from(2), ExitCode::from(2)]);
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
