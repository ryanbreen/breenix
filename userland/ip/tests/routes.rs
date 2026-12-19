#[path = "../../crates/bu-netcfg/tests/support/routes.rs"]
mod support;
#[test]
fn default_and_connected_rows() {
    let rows = support::populated(env!("CARGO_BIN_EXE_ip"), &["route"]);
    assert!(rows.contains("metric 7"));
    assert!(rows.contains(&format!(
        "proto kernel scope link src {}",
        std::net::Ipv4Addr::from(0xc0000207)
    )));
}
