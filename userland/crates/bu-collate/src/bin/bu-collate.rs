//! Stable keys only. A last-resort line comparison would hide false ties.
#![forbid(unsafe_code)]
use bu_collate::{general_numeric, human_numeric, month, version};
fn main() {
    let mode = std::env::args().nth(2).unwrap();
    let mut lines = std::io::stdin()
        .lines()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    lines.sort_by(|a, b| match mode.as_str() {
        "-V" => version(a, b),
        "-h" => human_numeric(a, b),
        "-g" => general_numeric(a, b),
        "-M" => month(a).cmp(&month(b)),
        _ => unreachable!(),
    });
    for line in lines {
        println!("{line}");
    }
}
