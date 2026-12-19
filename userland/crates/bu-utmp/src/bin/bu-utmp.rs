//! Decode the captured records, then reconstruct their wire bytes.
#![forbid(unsafe_code)]
use std::io::{self, Read, Write};
fn main() -> io::Result<()> {
    let mut data = Vec::new();
    io::stdin().read_to_end(&mut data)?;
    for row in bu_utmp::read(&data)? {
        io::stdout().write_all(&row.encode(bu_utmp::Layout::Wide)?)?;
    }
    Ok(())
}
