use super::*;

#[test]
fn combined_write_reports_live_values_after_the_slew() {
    let args = ["-f-1", "-t", "1001", "-o-80"].map(OsString::from);
    let mut trace = Vec::new();
    let mut out = Vec::new();
    run(
        &args,
        |request| {
            trace.push(request);
            // SINGLESHOT returns the previous offset. Only the next read sees the new one.
            let offset = if request == Request::Read { -78 } else { 0 };
            Ok(State {
                offset,
                frequency: -1,
                status: 0,
                tick: 1001,
            })
        },
        &mut out,
    )
    .unwrap();
    assert_eq!(
        trace,
        [
            Request::Rate {
                frequency: Some(-1),
                tick: Some(1001)
            },
            Request::Offset(-80),
            Request::Read,
        ]
    );
    assert_eq!(
        out,
        b"       offset: -78\n    frequency: -1\n       status: 0\n         tick: 1001\n"
    );
}

#[test]
fn quiet_does_not_mask_a_denied_write() {
    let args = ["-qf", "0"].map(OsString::from);
    let mut out = Vec::new();
    let error = run(
        &args,
        |request| {
            assert_eq!(
                request,
                Request::Rate {
                    frequency: Some(0),
                    tick: None
                }
            );
            // EPERM from adjtimex(2), Breenix errno 1.
            Err(io::Error::from_raw_os_error(1))
        },
        &mut out,
    )
    .unwrap_err();
    assert_eq!(error, "Operation not permitted");
    assert!(out.is_empty());
}

#[test]
fn reject_invalid_combination_before_any_write() {
    for (args, message) in [
        (["-f1", "-o1000000001"], "invalid offset: '1000000001'"),
        (["-o1", "-t2x"], "invalid tick: '2x'"),
        (["-f1", "extra"], "unexpected operand: 'extra'"),
    ] {
        assert_eq!(
            run(
                &args.map(OsString::from),
                |_| panic!("clock touched"),
                &mut Vec::new()
            )
            .unwrap_err(),
            message
        );
    }
}
