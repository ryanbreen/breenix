//! A replayed route change carries its device's name, so replay tells one
//! device from another as the live call does.
use std::{fs, net::Ipv4Addr, process::Command};

/// The rtentry for `add default gw` the first host of the documentation
/// network, as `route/suite/fixtures/kernel-gateway.json` records it.
const ENTRY: &str = "00000000000000000200000000000000000000000000000002000000c000020100000000000000000200000000000000000000000000000003000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000";

fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

fn add_via(dev: &str) -> bool {
    let root = std::env::temp_dir().join(format!("route-device-{}-{dev}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("ioctl"),
        "test0 3 43 1 1400 02:00:00:00:00:03 c0000207 ffffff00 0\n\
         test1 4 43 1 1400 02:00:00:00:00:04 c0000307 ffffff00 0\n",
    )
    .unwrap();
    // One SIOCADDRT record: request, length, the rtentry and then the
    // device name in place of the pointer a live call passes, and errno 0.
    let mut record = 0x890bu32.to_le_bytes().to_vec();
    record.extend(136u32.to_le_bytes());
    record.extend(hex(ENTRY));
    let mut name = [0u8; 16];
    name[..5].copy_from_slice(b"test0");
    record.extend(name);
    record.extend(0i32.to_le_bytes());
    fs::write(root.join("requests"), record).unwrap();
    let gateway = Ipv4Addr::from(0xc0000201).to_string();
    let result = Command::new(env!("CARGO_BIN_EXE_route"))
        .args(["-n", "add", "default", "gw", &gateway, "dev", dev])
        .env("BU_NETCFG_ROOT", &root)
        .output()
        .unwrap();
    fs::remove_dir_all(root).unwrap();
    result.status.success()
}

#[test]
fn replay_matches_the_recorded_device() {
    assert!(add_via("test0"));
    assert!(!add_via("test1"));
}
