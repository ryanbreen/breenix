//! Suite adapter for grep -Po and -zPo captures. Never installed.
#![forbid(unsafe_code)]
use bu_bytes::ByteSlice;
use bu_pcre::Regex;
use std::io::{Read, Write};
use std::process::ExitCode;

fn main() -> std::io::Result<ExitCode> {
    let mut args = std::env::args().skip(1);
    let sep = match args.next().as_deref() {
        Some("-Po" | "-aPo") => b'\n',
        Some("-zPo") => b'\0',
        _ => panic!("unexpected suite arguments"),
    };
    let re = Regex::new(&args.next().unwrap()).unwrap();
    let mut input = Vec::new();
    std::io::stdin().read_to_end(&mut input)?;
    let mut out = std::io::stdout().lock();
    let mut status = ExitCode::FAILURE;
    for chunk in input.split_inclusive(|&b| b == sep) {
        let record = chunk.strip_suffix(&[sep]).unwrap_or(chunk);
        let mut at = 0;
        while let Some(span) = re.find_at_bytes(record, at).unwrap() {
            status = ExitCode::SUCCESS;
            at = span.end;
            if span.is_empty() {
                let Some(c) = record[at..].units().next() else {
                    break;
                };
                at += c.width();
            } else {
                out.write_all(&record[span])?;
                out.write_all(&[sep])?;
            }
        }
    }
    Ok(status)
}
