use std::{fs, net::Ipv4Addr, process::Command};

pub fn populated(binary: &str, args: &[&str]) -> String {
    let root = std::env::temp_dir().join(format!("route-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    fs::create_dir_all(root.join("proc/net")).unwrap();
    fs::write(root.join("proc/net/route"),"Iface Destination Gateway Flags RefCnt Use Metric Mask MTU Window IRTT\ntest0 00000000 010200C0 0003 0 0 7 00000000 0 0 0\ntest0 000200C0 00000000 0001 0 0 0 00FFFFFF 0 0 0\n").unwrap();
    fs::write(
        root.join("ioctl"),
        "test0 3 43 1 1400 02:00:00:00:00:03 c0000207 ffffff00 0\n",
    )
    .unwrap();
    let result = Command::new(binary)
        .args(args)
        .env("BU_NETCFG_ROOT", &root)
        .output()
        .unwrap();
    fs::remove_dir_all(root).unwrap();
    assert!(result.status.success());
    let output = String::from_utf8(result.stdout).unwrap();
    assert!(output.contains(&Ipv4Addr::from(0xc0000201).to_string()));
    assert!(output.contains(&Ipv4Addr::from(0xc0000200).to_string()));
    output
}
