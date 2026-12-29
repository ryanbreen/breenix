//! Run suites on the programs that the image has, each at its place in the layout. None of them
//! is built, and the pass records that `btest install` trusts are neither read nor written.
use super::*;
use std::os::unix::fs::MetadataExt;

/// Whether the program has the owner, the group, and the mode that the layout gives it, and
/// each account can start it. A suite says little about a program that the image spoiled.
fn check(program: &Path, mode: u32, gid: u32) -> Result<(), String> {
    let context = |e| format!("{}: {e}", program.display());
    let found = fs::symlink_metadata(program).map_err(|e| context(e.to_string()))?;
    if !found.is_file() {
        return Err(context("not a regular file".into()));
    }
    let of = |uid, gid, mode| format!("owner {uid}, group {gid}, and mode {mode:04o}");
    let (has, wants) = (of(found.uid(), found.gid(), found.mode() & 0o7777), of(0, gid, mode));
    if has != wants {
        return Err(context(format!("it has {has}, and the layout gives it {wants}")));
    }
    if mode & 0o001 == 0 {
        return Err(context("an ordinary account cannot start it".into()));
    }
    Ok(())
}

pub fn run(
    names: &[String],
    graph: &selection::Graph,
    helper: &dyn Fn(&str) -> Result<Option<PathBuf>, String>,
    id: &str,
    json: bool,
) -> Result<(Vec<Json>, bool), String> {
    let mut suites = Vec::new();
    for name in names {
        let dir = graph.suite_dir(name)?;
        let suite = named_suite(&dir, name)?;
        let (program, mode, gid) = install::placement(name).map_err(|e| format!("{name}: {e}"))?;
        let sha256 = sha256(&program)?;
        let sound = check(&program, mode, gid);
        suites.push((program, sha256, dir, suite, sound));
    }
    let mut results = Vec::new();
    let mut failed = false;
    for (program, sha256, dir, suite, sound) in suites {
        let binary = [
            ("path", program.display().to_string().into()),
            ("sha256", sha256.into()),
        ];
        let mut result = BTreeMap::from([
            ("binary".into(), Json::object(binary)),
            ("pkg".into(), suite.program.clone().into()),
        ]);
        let cases = sound.and_then(|()| helper(&suite.program)).and_then(|helper| {
            run_suite(&dir, &suite, &program, helper.as_deref(), true, id, json)
        });
        match cases {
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

#[test]
fn a_program_with_another_mode_fails_its_suite() {
    let path = env::temp_dir().join(format!("btest-mode-{}", process::id()));
    fs::write(&path, "").unwrap();
    let found = fs::metadata(&path).unwrap();
    for mode in [0o755, 0o555, 0o4755, 0o700] {
        fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
        let result = check(&path, 0o4755, found.gid());
        // Only root can make a file of root's, so the owner is wrong for another runner.
        assert_eq!(result.is_ok(), mode == 0o4755 && found.uid() == 0, "{result:?}");
        let error = result.err().unwrap_or_default();
        assert!(found.uid() == 0 || error.contains(&format!("mode {mode:04o}, and")), "{error}");
    }
    assert!(check(&path.with_extension("none"), 0o755, 0).is_err());
    fs::remove_file(path).unwrap();
}
