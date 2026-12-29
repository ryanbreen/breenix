//! Run suites on the programs that the image has, each at its place in the layout. None of them
//! is built, and the pass records that `btest install` trusts are neither read nor written.
use super::*;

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
        let (program, ..) = install::placement(name).map_err(|e| format!("{name}: {e}"))?;
        let sha256 = sha256(&program)?;
        suites.push((program, sha256, dir, suite));
    }
    let mut results = Vec::new();
    let mut failed = false;
    for (program, sha256, dir, suite) in suites {
        let binary = [
            ("path", program.display().to_string().into()),
            ("sha256", sha256.into()),
        ];
        let mut result = BTreeMap::from([
            ("binary".into(), Json::object(binary)),
            ("pkg".into(), suite.program.clone().into()),
        ]);
        let cases = helper(&suite.program).and_then(|helper| {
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
