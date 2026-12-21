use bu_proc::*;
use std::{fs, os::unix::fs::symlink};
#[test]
fn snapshot() -> std::io::Result<()> {
    let dir = std::env::temp_dir().join(format!("proc-fixture-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let p = dir.join("proc");
    for name in ["12/task/13", "12/fd", "net"] {
        fs::create_dir_all(p.join(name))?;
    }
    fs::create_dir(dir.join("etc"))?;
    fs::write(dir.join("etc/passwd"), b"a\xff:x:25:26::/:/\n")?;
    fs::write(
        p.join("12/stat"),
        format!(
            "12 (a ) b) S 7 2 2 34816 {}-3 {}0\n",
            "0 ".repeat(11),
            "0 ".repeat(32)
        ),
    )?;
    fs::write(p.join("12/status"), "State:\tBlocked\nUid:\t25 25 25 25\n")?;
    fs::write(p.join("12/cmdline"), b"a\xff\0\0z\0")?;
    symlink("socket:[42]", p.join("12/fd/4"))?;
    let r = Proc::new(&dir);
    let list = r.select(|s| s.ppid == 7)?;
    assert_eq!(list[0].comm, b"a ) b");
    assert_eq!(list[0].field(19), Some(-3));
    assert_eq!(terminal(list[0].tty), "pts/0");
    assert_eq!(r.user(25)?, b"a\xff");
    assert_eq!(r.status(12)?[b"State".as_slice()], b"Blocked");
    assert_eq!(r.cmdline(12)?, [b"a\xff".to_vec(), vec![], vec![b'z']]);
    assert_eq!(r.tasks(12)?, [13]);
    assert_eq!(r.fd(12)?[&4].to_str(), Some("socket:[42]"));
    fs::write(
        p.join("12/smaps"),
        b"100-200 r-xp 0 08:01 5 /a b\xff\nRss: 4 kB\nVmFlags: rd ex\n",
    )?;
    let m = r.smaps(12)?;
    assert_eq!(m[0].path, b"/a b\xff");
    assert_eq!(m[0].details[b"Rss".as_slice()], b"4 kB");
    fs::write(p.join("net/tcp"),"sl local_address rem_address st\n0: 0100007F:1F90 00000000:0000 0A\n1: 0100007F:1F90 00000000:0000 01 0:0 0:0 0 25 0 42\n")?;
    let rows = r.net(Net::Tcp)?;
    assert_eq!(rows[0].inode, None);
    assert_eq!(rows[1].inode, Some(42));
    fs::write(p.join("loadavg"), "0.12 0.34 1.2 1/7 42\n")?;
    assert_eq!(r.loadavg()?.total, Some(7));
    fs::write(p.join("meminfo"), "MemFree: 80 kB\n")?;
    fs::write(p.join("vmstat"), "pgfault 100\n")?;
    assert_eq!(r.meminfo()?[b"MemFree".as_slice()], 80);
    assert_eq!(r.vmstat()?[b"pgfault".as_slice()], 100);
    fs::remove_dir_all(dir)
}
