//! The committed batteries: each header matches its steps, each battery has
//! goldens, and coverage.tsv is what `battery --coverage` generates today.
use battery::{coverage, record, script::Script};
use bu_case::json::Json;
use std::{collections::BTreeMap, fs, path::PathBuf, process::ExitCode};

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

/// A candidate whose output matches but whose median time is several times
/// the reference's fails on time alone, with five runs of each side by
/// default and a message of its own.
#[test]
fn a_slow_candidate_fails_the_time_bound() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;
    let scratch = std::env::temp_dir().join(format!("battery-timing-{}", std::process::id()));
    let dir = scratch.join("slow");
    fs::create_dir_all(dir.join("input")).unwrap();
    fs::write(dir.join("input/a"), b"same output\n").unwrap();
    fs::write(dir.join("battery.sh"), "# battery: slow. One step.\n# commands:\n#   cat\n# end\ncat a\n").unwrap();
    // The candidate's shell counts to 20000 before running the step, so
    // its output matches the reference's and its time is far over 1.2x.
    let slow = scratch.join("slow-sh");
    fs::write(&slow, "#!/bin/sh\ni=0\nwhile [ $i -lt 20000 ]; do i=$((i+1)); done\nexec /bin/sh \"$@\"\n").unwrap();
    fs::set_permissions(&slow, fs::Permissions::from_mode(0o755)).unwrap();
    let battery = env!("CARGO_BIN_EXE_battery");
    let recorded = Command::new(battery)
        .args(["--path", "/bin:/usr/bin", "--sh", "/bin/sh", "--record"])
        .arg(dir.join("golden"))
        .arg(&dir)
        .arg(scratch.join("record-work"))
        .status()
        .unwrap();
    assert!(recorded.success());
    let run = |json: bool, work: &str| {
        let mut command = Command::new(battery);
        command
            .args(["--path", "/bin:/usr/bin", "--sh"])
            .arg(&slow)
            .args(["--reference-path", "/bin:/usr/bin", "--reference-sh", "/bin/sh"]);
        if json {
            command.arg("--json");
        }
        command.arg(&dir).arg(scratch.join(work)).output().unwrap()
    };
    let (json, text) = (run(true, "json-work"), run(false, "text-work"));
    fs::remove_dir_all(&scratch).unwrap();
    assert_eq!((json.status.code(), text.status.code()), (Some(1), Some(1)));
    let text_json = String::from_utf8(json.stdout).unwrap();
    let Ok(Json::Object(report)) = Json::parse(text_json.trim_end()) else { panic!("{text_json}") };
    let field = |object: &BTreeMap<String, Json>, key: &str| match object.get(key) {
        Some(Json::String(s) | Json::Number(s)) => s.clone(),
        other => panic!("{key}: {other:?} in {text_json}"),
    };
    let fields: Vec<String> = ["result", "outputs", "timing", "bound"].iter().map(|k| field(&report, k)).collect();
    assert_eq!(fields, ["fail", "pass", "fail", "1.2"], "{text_json}");
    for side in ["candidate", "reference"] {
        let Some(Json::Object(side)) = report.get(side) else { panic!("{text_json}") };
        assert_eq!(field(side, "result"), "pass", "{text_json}");
        let Some(Json::Array(walls)) = side.get("wall_us") else { panic!("{text_json}") };
        assert_eq!(walls.len(), 5, "{text_json}");
    }
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.contains("slow candidate: pass (1 steps)"), "{text}");
    assert!(text.contains("over the bound of 1.2"), "{text}");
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
