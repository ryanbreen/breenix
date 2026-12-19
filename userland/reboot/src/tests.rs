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
