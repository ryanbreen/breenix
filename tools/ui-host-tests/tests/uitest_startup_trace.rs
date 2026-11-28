extern crate self as libbreenix;
#[path = "support/startup_sys.rs"]
mod startup_sys;
pub use startup_sys::{process, time};
// This target exercises startup stamps, leaving the teardown API to its own target.
#[allow(dead_code)]
#[path = "../../../libs/libuitest/src/startup.rs"]
mod startup;
use startup::{mark, Trace, PHASES};
#[test]
fn independent_mappings_publish_first_sample() {
    let root = std::env::temp_dir().join(format!("startup-trace-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let writer = Trace::create(&root).unwrap();
    let reader = Trace::open(&root).unwrap();
    assert_eq!(reader.snapshot().len(), PHASES.len());
    assert!(reader.snapshot().iter().all(|(_, ns)| *ns == 0));
    writer.at("configure-begin", 41);
    reader.at("configure-begin", 42);
    assert_eq!(
        reader
            .snapshot()
            .into_iter()
            .find(|(name, _)| *name == "configure-begin")
            .unwrap(),
        ("configure-begin", 41)
    );
    reader.mark("app-commit");
    assert_eq!(
        writer
            .snapshot()
            .into_iter()
            .find(|(name, _)| *name == "app-commit")
            .unwrap(),
        ("app-commit", 99)
    );
    reader.at("unknown", 500);
    assert_eq!(
        writer
            .snapshot()
            .into_iter()
            .find(|(name, _)| *name == "first-composite")
            .unwrap()
            .1,
        0
    );
    std::env::set_var("BREENIX_CONFIG_ROOT", &root);
    mark("scene-ready");
    assert_eq!(
        writer
            .snapshot()
            .into_iter()
            .find(|(name, _)| *name == "scene-ready")
            .unwrap()
            .1,
        99
    );
    drop(reader);
    drop(writer);
    std::fs::remove_dir_all(root).unwrap();
}
