//! Run suites through the links of an installed bu. The binary comes from the
//! image, so there is no build step, and the pass records that `btest install` trusts
//! are neither read nor written.
use super::*;
use std::os::unix::fs::MetadataExt;

/// The suite for bu's own dispatch and the commands only Breenix links into it.
/// It stays out of crates/bu, which the portable tree shares with other hosts.
const DISPATCH: &str = "btest/bu";

pub fn run(
    dir: &Path,
    names: &[String],
    workspace: &Path,
    graph: &selection::Graph,
    id: &str,
    json: bool,
) -> Result<(Vec<Json>, bool), String> {
    let dir = dir
        .canonicalize()
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    let bu = dir.join("bu");
    let binary = Json::object([
        ("path", bu.display().to_string().into()),
        ("sha256", sha256(&bu)?.into()),
    ]);
    let mut suites = Vec::new();
    for name in names {
        let path = if name == "bu" {
            workspace.join(DISPATCH)
        } else {
            graph.suite_dir(name)?
        };
        let suite = named_suite(&path, name)?;
        suites.push((link(&dir, name)?, path, suite));
    }
    let mut results = Vec::new();
    let mut failed = false;
    for (link, path, suite) in suites {
        let mut result = BTreeMap::from([
            ("binary".into(), binary.clone()),
            ("pkg".into(), suite.program.clone().into()),
        ]);
        match run_suite(&path, &suite, &link, true, id, json) {
            Ok(cases) => {
                failed |= !selection::complete(&cases, suite.cases.len());
                result.extend(cases);
            }
            Err(error) => {
                result.insert("error".into(), error.into());
                failed = true;
            }
        }
        results.push(Json::Object(result));
    }
    Ok((results, failed))
}

/// A name in DIR counts only if it leads to DIR/bu. Otherwise a run over a
/// directory of individual binaries would be recorded as a run of bu.
fn link(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let file = |name: &str| {
        let path = dir.join(name);
        match fs::metadata(&path) {
            Ok(meta) => Ok((path, (meta.dev(), meta.ino()))),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    };
    let (bu, target) = file("bu")?;
    let (path, found) = file(name)?;
    if found != target {
        return Err(format!(
            "{} is not a link to {}",
            path.display(),
            bu.display()
        ));
    }
    Ok(path)
}

#[test]
fn only_links_to_bu_are_accepted() {
    use std::os::unix::fs::symlink;
    let root = Stage(env::temp_dir().join(format!("btest-links-{}", process::id())));
    fs::create_dir(&root.0).unwrap();
    for name in ["bu", "individual"] {
        fs::write(root.0.join(name), "same bytes").unwrap();
    }
    symlink("bu", root.0.join("cat")).unwrap();
    symlink("cat", root.0.join("chained")).unwrap();
    symlink("individual", root.0.join("other")).unwrap();
    fs::hard_link(root.0.join("bu"), root.0.join("hard")).unwrap();
    for name in ["bu", "cat", "chained", "hard"] {
        assert_eq!(link(&root.0, name).unwrap(), root.0.join(name));
    }
    for name in ["individual", "other"] {
        let error = link(&root.0, name).unwrap_err();
        assert!(error.contains("is not a link to"), "{error}");
    }
    assert!(link(&root.0, "absent").is_err());
}
