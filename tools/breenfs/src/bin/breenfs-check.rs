//! breenfs-check [--full] IMAGE
//!
//! Checks a breenfs image against docs/fs/breenfs-format.md section 3 and prints one finding per
//! line: `error <ID> <detail>` or `warning <detail>`. Exit 0 clean, 1 warnings only, 4 any
//! error, 8 unreadable or no valid superblock slot. With --full, a single-ROOT cut whose
//! writable cleanup the bounded recovery service cannot certify adds RS1, or RS2 when the
//! format checks found no error (otherwise RS2 restates that error). A usage error also exits 8, since no
//! image was checked.

#[path = "../check/mod.rs"]
mod check;
#[path = "../recovery_space.rs"]
mod recovery_space;

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::exit;

const USAGE: &str = "usage: breenfs-check [--full] IMAGE";

fn main() {
    let mut full = false;
    let mut image: Option<PathBuf> = None;
    for arg in std::env::args_os().skip(1) {
        if arg == "--full" {
            full = true;
        } else if arg == "-h" || arg == "--help" {
            println!("{USAGE}");
            exit(0);
        } else if image.is_none() && !starts_with_dash(&arg) {
            image = Some(PathBuf::from(arg));
        } else {
            eprintln!("breenfs-check: unexpected argument {}\n{USAGE}", arg.to_string_lossy());
            exit(check::EXIT_UNREADABLE);
        }
    }
    let Some(image) = image else {
        eprintln!("{USAGE}");
        exit(check::EXIT_UNREADABLE);
    };
    let mut outcome = check::check(&image, full);
    if full && outcome.code != check::EXIT_UNREADABLE {
        let format_error = outcome.code == 4;
        if let Some((id, detail)) = recovery_space::finding(&image) {
            // RS2 is the writer's evaluator refusing a cut for a reason other
            // than space. When a format check has already named an error, that
            // refusal restates it (an invalid node is Tree(InvalidNode) to the
            // evaluator) and adds no finding. RS1, a space verdict, is
            // reported as before, and RS2 still reports on an image the
            // format checks passed, where it is the only finding.
            if id != "RS2" || !format_error {
                outcome.lines.push(format!("error {id} {detail}"));
                outcome.code = 4;
            }
        }
    }
    let mut out = io::stdout().lock();
    for line in &outcome.lines {
        if writeln!(out, "{line}").is_err() {
            break;
        }
    }
    let _ = out.flush();
    if let Some(why) = outcome.fatal {
        eprintln!("breenfs-check: {why}");
    }
    exit(outcome.code);
}

fn starts_with_dash(arg: &OsString) -> bool {
    arg.to_string_lossy().starts_with('-')
}
