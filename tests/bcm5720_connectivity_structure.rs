use std::fs;

#[test]
fn post_lease_failures_report_the_shared_receive_snapshot() {
    let driver = fs::read_to_string("kernel/src/drivers/bcm5720/mod.rs").unwrap();
    let probe = fs::read_to_string("kernel/src/net/dns_probe.rs").unwrap();
    // The network works once the name server and the gateway have both answered.
    assert!(probe.contains("let answered = awaited.answer.load(Ordering::Acquire);"));
    assert!(probe.contains("let success = answered && awaited.echo.load(Ordering::Acquire);"));
    // One place reports of the first lease, whenever it comes.
    assert_eq!(driver.matches("Self::report_lease(slot, interface, lease);").count(), 1);
    assert_eq!(driver.matches("probe = dns_probe::Probe::new(interface, lease);").count(), 1);
    assert_eq!(driver.matches("report_failure(slot, &f, \"connectivity\")").count(), 1);
    assert_eq!(driver.matches("report_failure(slot, &f, \"DHCP\")").count(), 1);
    let helper = driver.split("fn report_failure(").nth(1).expect("shared snapshot helper");
    let helper = helper.split("\n    fn ").next().unwrap();
    for field in ["MBOX_INTERRUPT_0", "status.word(4) & 0xffff", "return_consumer", "std_producer", "rx_errored", "STAT_IN_OCTETS", "STAT_IN_DISCARDS", "RX_BD_INITIATOR_MODE", "RX_MAC_MODE", "phy_status()"] {
        assert!(helper.contains(field), "missing snapshot field {field}");
    }
    assert!(helper.contains("[bcm5720] {reason} failure:"));
    // The port and its guards are let go of before the logger is used.
    let taken = helper.find("let snapshot = with_port(slot, |port| (").unwrap();
    let released = taken + helper[taken..].find("\n        ));\n").unwrap();
    assert!(helper.find("if let Some(").unwrap() > released && helper.find("log::").unwrap() > released);
}
