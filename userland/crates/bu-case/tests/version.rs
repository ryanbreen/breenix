use bu_case::{expand_versions, Goldens};
use std::fs;

#[test]
fn a_golden_takes_each_version_from_the_named_manifest() {
    let root = std::env::temp_dir().join(format!("bu-version-{}", std::process::id()));
    let suite = root.join("tool/suite");
    fs::create_dir_all(suite.join("golden")).unwrap();
    for (package, version) in [("tool", "0.1.7"), ("kbd_mode", "2.0.10")] {
        fs::create_dir_all(root.join(package)).unwrap();
        // Only the package table's own version counts.
        let manifest = format!(
            "[package]\nname = \"{package}\"\nversion = \"{version}\"\n\
             [dependencies.other]\nversion = \"9.9.9\"\n"
        );
        fs::write(root.join(package).join("Cargo.toml"), manifest).unwrap();
    }
    let golden = |name: &str, text: &[u8]| fs::write(suite.join("golden").join(name), text);
    golden("show.out", b"\xff tool {version:tool}\n{version} {pid}\n").unwrap();
    golden("show.err", b"{prog}: {version:kbd_mode}, {version:tool}\n").unwrap();
    golden("show.status", b"0\n").unwrap();
    let loaded = Goldens::load(&suite, "show").unwrap();
    let unknown = expand_versions(&suite, b"{version:absent}".to_vec());
    let outside = expand_versions(&suite, b"{version:../tool}".to_vec());
    fs::remove_dir_all(&root).unwrap();

    assert_eq!(loaded.out, b"\xff tool 0.1.7\n{version} {pid}\n");
    assert_eq!(loaded.err, b"{prog}: 2.0.10, 0.1.7\n");
    // A name without a manifest must fail the case, not compare literally.
    assert!(unknown.unwrap_err().contains("absent"));
    assert!(outside.is_err());
}
