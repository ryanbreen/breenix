use super::*;
use selection::Graph;

#[test]
fn exact_selection_includes_transitive_consumers_and_reports_unknowns() {
    let root = fixture("graph");
    let graph = graph(&root.0);
    for (path, expected, unknown) in [
        ("userland/yes/src/deleted.rs", vec!["yes"], vec![]),
        (
            "userland/crates/shared/src/lib.rs",
            vec!["shared", "yes"],
            vec![],
        ),
        ("libs/base/Cargo.toml", vec!["shared", "yes"], vec![]),
        (
            "userland/crates/bu-sys/src/lib.rs",
            vec!["cat", "shared", "yes"],
            vec![],
        ),
        ("userland/Cargo.lock", vec!["cat", "shared", "yes"], vec![]),
        ("userland/Cargo.toml", vec!["cat", "shared", "yes"], vec![]),
        (
            "userland/yesterday/main.rs",
            vec![],
            vec!["userland/yesterday/main.rs"],
        ),
    ] {
        let (names, missing) = graph.select(&[path.to_owned()]);
        assert_eq!(names, expected, "{path}");
        assert_eq!(missing, unknown);
    }
}

#[test]
fn only_complete_pass_skips_and_each_input_invalidates_it() {
    let root = fixture("digest");
    let graph = graph(&root.0);
    let plan = |id| graph.plan("yes", id, &root.0).unwrap();
    let first = plan("tool-v1");
    assert!(!first.hit().unwrap());
    let binary = "a".repeat(64);
    for (passed, failed, unsupported) in [(0, 1, 1), (1, 0, 0), (0, 0, 1), (1, 0, 1)] {
        let counts = BTreeMap::from([
            ("passed".into(), Json::number(passed)),
            ("failed".into(), Json::number(failed)),
            ("unsupported".into(), Json::number(unsupported)),
        ]);
        first.record(&counts, 2, &binary).unwrap();
        assert_eq!(plan("tool-v1").hit().unwrap(), passed + unsupported == 2);
    }
    assert!(!plan("tool-v2").hit().unwrap());
    fs::write(root.0.join("userland/cat/src.rs"), "elsewhere").unwrap();
    assert!(plan("tool-v1").hit().unwrap());
    for file in [
        "userland/yes/src.rs",
        "userland/yes/suite/manifest.json",
        "userland/yes/suite/golden.out",
        "libs/base/src.rs",
        "userland/Cargo.toml",
        "userland/Cargo.lock",
        "userspace/commands/btest/bootstrap/workspace.sh",
    ] {
        let path = root.0.join(file);
        fs::write(&path, "edit").unwrap();
        assert!(!plan("tool-v1").hit().unwrap(), "{file}");
        fs::write(path, "original").unwrap();
    }
    let next = plan("tool-v2");
    let complete = BTreeMap::from([
        ("passed".into(), Json::number(1)),
        ("failed".into(), Json::number(0)),
    ]);
    assert!(next.record(&complete, 1, &binary).unwrap());
    assert!(next.hit().unwrap());
    assert!(!first.hit().unwrap());
}

fn fixture(name: &str) -> Stage {
    let root = env::temp_dir().join(format!("btest-{name}-{}", process::id()));
    fs::create_dir(&root).unwrap();
    let root = Stage(root);
    for dir in [
        "userland/yes",
        "userland/cat",
        "userland/crates/shared",
        "userland/crates/bu-sys",
        "libs/base",
    ] {
        let path = root.0.join(dir);
        fs::create_dir_all(&path).unwrap();
        for file in ["Cargo.toml", "src.rs"] {
            fs::write(path.join(file), "original").unwrap();
        }
        if !dir.ends_with("base") && !dir.ends_with("bu-sys") {
            fs::create_dir(path.join("suite")).unwrap();
            for file in ["manifest.json", "golden.out"] {
                fs::write(path.join("suite").join(file), "original").unwrap();
            }
        }
    }
    fs::create_dir_all(root.0.join(BOOTSTRAP[0]).parent().unwrap()).unwrap();
    for file in ["userland/Cargo.toml", "userland/Cargo.lock"]
        .iter()
        .chain(&BOOTSTRAP)
    {
        fs::write(root.0.join(file), "original").unwrap();
    }
    root
}

#[test]
fn hosts_tsv_names_the_goldens_of_an_architecture() {
    let hosts = "list\tmacos-unsupported\tno\nlist\tgolden\tx86_64\nreverse\tstdout\tx86_64\n";
    let path = |arch, id, ext| golden(hosts, arch, id, ext).map(|p| p.display().to_string());
    for ext in ["out", "err", "status"] {
        let expected = format!("hosts/x86_64/golden/list.{ext}");
        assert_eq!(path("x86_64", "list", ext), Some(expected));
        assert_eq!(path("aarch64", "list", ext), None);
    }
    assert_eq!(path("x86_64", "reverse", "out").as_deref(), Some("hosts/x86_64/reverse.out"));
    assert_eq!(path("x86_64", "reverse", "err"), None);
    assert_eq!(path("x86_64", "list", "tree"), None);
}

#[test]
fn a_case_says_what_breenix_lacks_in_a_known_word() {
    let hosts = "maximum\tmacos-unsupported\tno\nmax\tbreenix-unsupported\tdeadline-scheduling\n\
        max\tmacos-unsupported\tno\nbad\tbreenix-unsupported\tbroken\n";
    assert_eq!(lacks(hosts, "max"), Ok(Some("deadline-scheduling")));
    assert_eq!(lacks(hosts, "maximum"), Ok(None));
    assert!(lacks(hosts, "bad").is_err());
}

fn graph(root: &Path) -> Graph {
    let mut packages = vec![];
    let mut nodes = vec![];
    for (dir, name, deps) in [
        ("userland/yes", "yes", vec!["shared"]),
        ("userland/cat", "cat", vec![]),
        ("userland/crates/shared", "shared", vec!["base"]),
        ("userland/crates/bu-sys", "bu-sys", vec![]),
        ("libs/base", "base", vec![]),
    ] {
        packages.push(Json::object([
            ("id", name.into()),
            ("name", name.into()),
            (
                "manifest_path",
                root.join(dir)
                    .join("Cargo.toml")
                    .display()
                    .to_string()
                    .into(),
            ),
        ]));
        nodes.push(Json::object([
            ("id", name.into()),
            (
                "dependencies",
                Json::Array(deps.into_iter().map(Json::from).collect()),
            ),
        ]));
    }
    Graph::parse(
        root,
        Path::new("userland"),
        &Json::object([
            ("packages", Json::Array(packages)),
            ("resolve", Json::object([("nodes", Json::Array(nodes))])),
        ]),
    )
    .unwrap()
}
