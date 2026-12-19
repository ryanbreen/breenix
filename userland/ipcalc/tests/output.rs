#![forbid(unsafe_code)]
use std::process::Command;

#[test]
fn subnet_fields_for_a_host_inside_a_prefix() {
    use std::net::Ipv4Addr;
    let host = Ipv4Addr::from_bits(0xc000_0211);
    let mask = Ipv4Addr::from_bits(0xffff_ffe0);
    let network = host & mask;
    let broadcast = network | !mask;
    let output = Command::new(env!("CARGO_BIN_EXE_ipcalc"))
        .args(["-nbm", &format!("{host}/27")])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        output.stdout,
        format!("NETMASK={mask}\nBROADCAST={broadcast}\nNETWORK={network}\n").as_bytes()
    );
}
