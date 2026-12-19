#[path = "../../crates/bu-netcfg/tests/support/routes.rs"]
mod support;
#[test]
fn default_and_connected_rows() {
    let rows = support::populated(env!("CARGO_BIN_EXE_route"), &["-n"]);
    assert!(rows.split_whitespace().any(|s| s == "7"));
}
