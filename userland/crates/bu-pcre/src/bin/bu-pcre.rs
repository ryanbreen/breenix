//! Suite adapter for grep -Po and -zPo captures. Never installed.
use bu_pcre::Regex;
use std::io::{Read, Write};
use std::process::ExitCode;

fn main() -> std::io::Result<ExitCode> {
    let mut args = std::env::args().skip(1);
    let sep = match args.next().as_deref() {
        Some("-Po") => '\n',
        Some("-zPo") => '\0',
        _ => panic!("unexpected suite arguments"),
    };
    let re = Regex::new(&args.next().unwrap()).unwrap();
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let mut out = std::io::stdout().lock();
    let mut status = ExitCode::FAILURE;
    for record in input.split_terminator(sep) {
        let mut at = 0;
        while let Some(span) = re.find_at(record, at).unwrap() {
            status = ExitCode::SUCCESS;
            at = span.end;
            if span.is_empty() {
                let Some(c) = record[at..].chars().next() else {
                    break;
                };
                at += c.len_utf8();
            } else {
                write!(out, "{}{sep}", &record[span])?;
            }
        }
    }
    Ok(status)
}
