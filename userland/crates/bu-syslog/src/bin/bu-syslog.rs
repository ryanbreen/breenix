#![forbid(unsafe_code)]
use std::io::{self, Read};
fn main() -> io::Result<()> {
    #[cfg(target_os = "breenix")]
    {
        use std::os::unix::net::UnixDatagram;
        let socket = UnixDatagram::bind(bu_syslog::SOCKET)?;
        let sent = bu_syslog::local(13, b"probe", b"delivery");
        std::fs::remove_file(bu_syslog::SOCKET)?;
        sent?;
        let mut buf = [0; 128];
        let n = socket.recv(&mut buf)?;
        assert!(buf[..n].ends_with(b"probe: delivery"));
    }
    let mut data = Vec::new();
    io::stdin().read_to_end(&mut data)?;
    let pri = bu_syslog::priority(b"local3.warning").unwrap();
    let mut bytes = bu_syslog::Message {
        pri,
        host: b"-",
        stamp: b"-",
        tag: b"batch",
        pid: b"",
        modern: true,
    }
    .encode(&data);
    bytes.push(b'\n');
    std::io::Write::write_all(&mut io::stderr(), &bytes)?;
    Ok(())
}
