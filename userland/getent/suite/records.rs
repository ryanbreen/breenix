use super::*;

#[test]
fn successful_file_lookups() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!("records-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let ip = std::net::Ipv4Addr::LOCALHOST;
    let addr = ip.to_string();
    let host = format!("{ip} n alias");
    let net = format!("net {ip} alias");
    for (db, row, key, expected) in [
        ("passwd", "p:x:42:5::/:/", "42", "p:x:42:5::/:/"),
        ("group", "g:x:5:p", "5", "g:x:5:p"),
        ("shadow", "p:!:1:0:3:2:::", "p", "p:!:1:0:3:2:::"),
        ("gshadow", "g:!:a:b", "g", "g:!:a:b"),
        ("hosts", &host, "alias", &format!("{addr:<16}n alias")),
        (
            "networks",
            &net,
            &addr,
            &format!("{:<22}{addr} alias", "net"),
        ),
        (
            "services",
            "demo 5/udp alias",
            "alias/udp",
            "demo                  5/udp alias",
        ),
        (
            "protocols",
            "demo 6 alias",
            "6",
            "demo                  6 alias",
        ),
        ("ethers", "00:01:02:03:04:05 n", "n", "0:1:2:3:4:5 n"),
    ] {
        std::fs::write(dir.join(db), row).unwrap();
        let args = ["-s", "files", db, key].map(OsString::from);
        let mut out = Vec::new();
        assert_eq!(run(&args, &dir, &mut out).unwrap(), 0, "{db}");
        assert_eq!(out, format!("{expected}\n").as_bytes(), "{db}");
        std::fs::remove_file(dir.join(db)).unwrap();
    }
    std::fs::remove_dir(dir).unwrap();
}
