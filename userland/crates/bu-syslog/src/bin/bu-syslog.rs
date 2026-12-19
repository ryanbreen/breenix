use std::io::{self, Read};
fn main() -> io::Result<()> {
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
