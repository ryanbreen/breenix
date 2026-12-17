use bu_case::Suite;

#[test]
fn mutations_are_replayable_and_unmetered_runs_fail() {
    let text = r#""fuzz":{"seed":17,"count":3,"mutation":"length","offset":2,"status":1,"steps":10,"memory":4194304}"#;
    let parsed = suite(text).unwrap();
    let generate = |c: &bu_case::Case| c.fuzz.as_ref().unwrap().mutate(b"abcdefgh").unwrap();
    let bytes = generate(&parsed.cases[0]);
    assert_eq!(bytes, generate(&suite(text).unwrap().cases[0]));
    assert_ne!(bytes, generate(&parsed.cases[1]));
    assert_eq!(&bytes[..2], b"ab");
    assert_eq!(&bytes[6..], b"gh");
    let fuzz = parsed.cases[0].fuzz.as_ref().unwrap();
    assert_eq!(
        fuzz.check("1", b"error\nBTEST_STEPS=10\n").unwrap(),
        b"error\n"
    );
    assert!(fuzz.check("1", b"error\nBTEST_STEPS=11\n").is_err());
    assert!(fuzz.check("1", b"error\n").is_err());
    assert!(fuzz.check("0", b"BTEST_STEPS=1\n").is_err());
}

#[test]
fn tree_never_descends_through_a_link_and_detects_content_changes() {
    use std::fs;
    use std::os::unix::fs::{symlink, MetadataExt};

    let root = std::env::temp_dir().join(format!("bu-tree-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("dir")).unwrap();
    let link = root.join("dir/link");
    symlink("..", &link).unwrap();
    // macOS applies the umask to new symlinks.
    let mode = fs::symlink_metadata(&link).unwrap().mode() & 0o7777;
    fs::write(root.join("dir/file"), b"one").unwrap();
    let parsed = suite(r#""tree":["dir"]"#).unwrap();
    let case = &parsed.cases[0];
    let before = case.record_tree(&root);
    fs::write(root.join("dir/file"), b"two").unwrap();
    let after = case.record_tree(&root);
    let escape = suite(r#""tree":["dir/link/dir/file"]"#).unwrap();
    let escaped = escape.cases[0].record_tree(&root);
    fs::remove_dir_all(root).unwrap();

    let before = before.unwrap();
    let listing = std::str::from_utf8(&before).unwrap();
    let record = listing
        .lines()
        .find_map(|line| line.strip_prefix("6469722f6c696e6b ")) // dir/link
        .unwrap();
    assert_eq!(record, format!("symlink {mode:04o} self:self 2 2e2e - -"));
    assert_ne!(before, after.unwrap());
    assert!(escaped.is_err());
}

fn suite(field: &str) -> Result<Suite, String> {
    Suite::parse(&format!(
        r#"{{"format":1,"program":"xz","binary":"xz","cases":[{{"id":"bad","argv":["-d"],"source":"gnu",{field}}}]}}"#
    ))
}

#[test]
fn fuzz_expands_seed_and_requires_both_bounds() {
    for kind in ["truncate", "flip", "length"] {
        let fields = format!(
            r#""fuzz":{{"seed":0,"count":3,"mutation":"{kind}","status":2,"steps":20,"memory":8388608}}"#
        );
        let parsed = suite(&fields).unwrap();
        let ids: Vec<_> = parsed.cases.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["bad-0", "bad-1", "bad-2"]);
        for key in ["steps", "memory", "count", "status"] {
            assert!(suite(&fields.replace(key, "unknown")).is_err());
        }
    }
}

#[test]
fn tree_paths_require_safe_components_even_as_bytes() {
    suite(r#""tree":["out",{"path":"new","mtime":true},{"hex":"ff"}]"#).unwrap();
    for path in [
        r#""/x""#,
        r#""a/../b""#,
        r#"{"hex":"2e2e2fff"}"#,
        r#""a","a""#,
    ] {
        assert!(suite(&format!(r#""tree":[{path}]"#)).is_err());
    }
}
