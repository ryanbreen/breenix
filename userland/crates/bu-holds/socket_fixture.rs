use super::fixture::Fixture;
use std::{fs, net::Ipv4Addr, os::unix::fs::symlink};

// K23 rows (kernel/src/net/socket_rows.rs). Only readable socket links can
// identify holders, even if a different descriptor has the same inode.
pub fn sockets(name: &str) -> Fixture {
    let f = Fixture::new(name);
    let net = f.0.procfs().join("net");
    fs::create_dir(&net).unwrap();
    let local = u32::from_le_bytes(Ipv4Addr::LOCALHOST.octets());
    fs::write(
        f.1.join("etc/hosts"),
        format!("{} fixture alias\n", Ipv4Addr::LOCALHOST),
    )
    .unwrap();
    fs::write(
        f.1.join("etc/services"),
        b"web 80/tcp www\ndatagram 53/udp\nsecure 443/tcp\n",
    )
    .unwrap();
    fs::write(net.join("tcp"),format!("sl local_address rem_address st tx_queue rx_queue tr tm->when retrnsmt uid timeout inode\n\
        0: {local:08X}:0050 00000000:0000 0A 0:0 0:0 0 13 0 96\n\
        1: {local:08X}:ABCD {local:08X}:01BB 01 0:0 0:0 0 13 0 99\n\
        2: 00000000:0051 00000000:0000 0A 0:0 0:0 0 42 0 100\n")).unwrap();
    fs::write(net.join("udp"), b"sl local_address rem_address st tx_queue rx_queue tr tm->when retrnsmt uid timeout inode\n\
        0: 00000000:0035 00000000:0000 07 0:0 0:0 0 13 0 97\n").unwrap();
    fs::write(
        net.join("unix"),
        b"Num RefCount Protocol Flags Type St Inode Path\n\
        00000000: 00000002 00000000 00010000 0001 01 98 @a b\xff\n",
    )
    .unwrap();
    let dir = f.0.process(27);
    for (fd, inode) in [(5, 96), (6, 97), (7, 98), (8, 99)] {
        if fd != 5 {
            symlink(format!("socket:[{inode}]"), dir.join(format!("fd/{fd}"))).unwrap();
        }
        fs::write(
            dir.join(format!("fdinfo/{fd}")),
            format!("pos:\t0\nflags:\t02\nino:\t{inode}\n"),
        )
        .unwrap();
    }
    symlink("pipe:[100]", dir.join("fd/9")).unwrap();
    // Simulate descriptor reuse between readlink and fdinfo.
    symlink("socket:[101]", dir.join("fd/10")).unwrap();
    fs::write(dir.join("fdinfo/10"), b"ino:\t100\n").unwrap();
    let foreign = f.0.process(28);
    fs::create_dir(&foreign).unwrap();
    fs::write(
        foreign.join("stat"),
        b"28 (other) S 1 28 28 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 411\n",
    )
    .unwrap();
    fs::write(foreign.join("status"), b"Uid:\t42 42 42 42\n").unwrap();
    f
}
