#[path = "../../crates/bu-netcfg/tests/support/routes.rs"]
mod support;
#[test]
fn default_and_connected_rows() {
    let rows = support::populated(env!("CARGO_BIN_EXE_netstat"), &["-r"]);
    assert!(rows.contains(&std::net::Ipv4Addr::UNSPECIFIED.to_string()));
    assert!(!rows.contains('*'));
}
