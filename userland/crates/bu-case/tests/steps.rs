use bu_case::{json::Json, Suite};

#[test]
fn stty_scripts() {
    let Json::Object(mut manifest) =
        Json::parse(include_str!("../../../stty/suite/manifest.json")).unwrap()
    else {
        unreachable!()
    };
    let Json::Array(cases) = manifest.remove("cases").unwrap() else {
        unreachable!()
    };
    let mut failures = Vec::new();
    for case in cases {
        let source = format!(r#"{{"format":1,"program":"stty","binary":"stty","cases":[{case}]}}"#);
        if let Err(e) = Suite::parse(&source) {
            failures.push((case, e));
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}
