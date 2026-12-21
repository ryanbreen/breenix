use super::*;
#[test]
fn forced_and_record_only() {
    assert_eq!(
        plan("halt", b"-fp").unwrap(),
        Plan::Stop("poweroff", true, true)
    );
    assert_eq!(
        plan("reboot", b"-f").unwrap(),
        Plan::Stop("reboot", true, true)
    );
    assert_eq!(
        plan("poweroff", b"-d").unwrap(),
        Plan::Stop("poweroff", false, false)
    );
    assert_eq!(plan("halt", b"-wf").unwrap(), Plan::Record(true));
    assert_eq!(plan("reboot", b"-wd").unwrap(), Plan::Record(false));
}

#[test]
fn operands_and_unknown_options_are_usage_errors() {
    // The reference takes no operands, and stops at `--` like getopt(3).
    for words in [&b"extra"[..], b"-", b"--\0-w", b"-x", b"-wdx", b"-h", b"-i"] {
        assert_eq!(plan("halt", words), Err(Usage), "{words:?}");
    }
}

#[test]
fn usage_names_the_invoked_command() {
    for name in ["halt", "reboot", "poweroff"] {
        let text = String::from_utf8(usage(name)).unwrap();
        assert!(text.starts_with(&format!("Usage: {name} [-fpwdn]\nAsk init to {name}. ")));
        assert!(text.ends_with(" wtmp.\n"));
    }
}

#[test]
fn only_root_may_record_or_stop() {
    // An unprivileged caller is refused before init is asked; `-w` with
    // `-d` writes no record and needs no privilege.
    assert!(needs_root(&Plan::Record(true)));
    assert!(needs_root(&Plan::Stop("halt", false, true)));
    assert!(needs_root(&Plan::Stop("reboot", true, false)));
    assert!(!needs_root(&Plan::Record(false)));
}
