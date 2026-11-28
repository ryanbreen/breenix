//! Retain startup and stop-phase evidence across a session shutdown.
extern crate self as libbreenix;

#[path = "support/startup_sys.rs"]
mod startup_sys;
pub use startup_sys::{process, time};

// The full module also exports host-independent startup publication methods.
#[allow(dead_code)]
#[path = "../../../libs/libuitest/src/startup.rs"]
mod startup;

#[path = "../../../libs/libuitest/src/session_teardown.rs"]
mod teardown;

#[test]
fn failed_stop_poll_names_the_phase_and_success_does_not_read_it() {
    let root = std::env::temp_dir().join(format!("ui-teardown-result-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let trace = startup::Trace::create(&root).unwrap();
    trace.teardown_mark(5);
    let error = teardown::wait_for_stop(
        &mut (&trace, 0),
        |(_, polls)| {
            *polls += 1;
            if *polls == 1 {
                Ok(false)
            } else {
                Err("session control deadline".into())
            }
        },
        |(trace, _)| trace.teardown_note(),
    )
    .unwrap_err();
    assert_eq!(
        error,
        "session control deadline; teardown-stage=root-delete-begin at=99"
    );

    let mut polls = 0;
    teardown::wait_for_stop(
        &mut polls,
        |polls| {
            *polls += 1;
            Ok(*polls == 2)
        },
        |_| panic!("successful teardown consulted the failure trace"),
    )
    .unwrap();
    assert_eq!(polls, 2);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn shared_stamps_outlive_unlink_without_changing_startup_records() {
    let root = std::env::temp_dir().join(format!("ui-teardown-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let writer = startup::Trace::create(&root).unwrap();
    let reader = startup::Trace::open(&root).unwrap();
    assert_eq!(reader.teardown_note(), "teardown-stage=unreached at=0");
    writer.at("connect-begin", 3);
    writer.mark("case-ready");
    let original = startup::phase_line(&reader.snapshot());
    assert!(startup::PHASES.len() < 128);
    assert!(startup::verdict(99, true));
    std::env::set_var("BREENIX_CONFIG_ROOT", &root);
    startup::at("first-composite", 7);
    startup::mark("app-commit");
    startup::teardown(1);
    assert_eq!(reader.teardown_note(), "teardown-stage=begin at=99");
    let baseline = startup::phase_line(&reader.snapshot());
    for stage in 2..=7 {
        writer.teardown_mark(stage);
    }
    std::fs::remove_dir_all(&root).unwrap();
    writer.teardown_mark(5);
    assert_eq!(
        reader.teardown_note(),
        "teardown-stage=root-delete-begin at=99"
    );
    writer.teardown_mark(6);
    assert_eq!(
        reader.teardown_note(),
        "teardown-stage=root-delete-done at=99"
    );
    assert_eq!(startup::phase_line(&reader.snapshot()), baseline);
    assert!(!original.contains("teardown"));
    assert!(!baseline.contains("teardown"));
}
