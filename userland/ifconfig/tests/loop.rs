use std::{
    fs,
    net::{Ipv4Addr, Ipv6Addr},
    process::Command,
};
#[test]
fn dual_stack_loopback() {
    let root = std::env::temp_dir().join(format!("ifconfig-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    bu_case::Fixture::parse(include_str!("dual/net.json"))
        .unwrap()
        .materialize(&root)
        .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_ifconfig"))
        .env("BU_NETCFG_ROOT", &root)
        .arg("lo")
        .output()
        .unwrap();
    fs::remove_dir_all(root).unwrap();
    let want = include_str!("dual/device.out")
        .replace("{loopback}", &Ipv4Addr::LOCALHOST.to_string())
        .replace("{loopmask}", &Ipv4Addr::from(0xff000000u32).to_string())
        .replace("{loop6}", &Ipv6Addr::LOCALHOST.to_string());
    assert_eq!(
        output.status.code(),
        Some(include_str!("dual/device.status").trim().parse().unwrap())
    );
    assert_eq!(output.stderr, include_bytes!("dual/device.err"));
    assert_eq!(output.stdout, want.as_bytes());
}
