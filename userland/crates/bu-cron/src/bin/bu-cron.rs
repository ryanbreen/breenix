#![forbid(unsafe_code)]
use std::io::{self, Read};
fn main() -> io::Result<()> {
    let mut data = Vec::new();
    io::stdin().read_to_end(&mut data)?;
    let jobs = bu_cron::parse(&data)?;
    assert!(jobs[0].reboot());
    assert!(jobs[1].due(0)?);
    assert!(jobs[2].due(3600)?);
    assert!(!jobs[2].due(3660)?);
    eprintln!("The syntax of the crontab file was successfully checked.");
    Ok(())
}
