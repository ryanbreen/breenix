//! Userspace writers that can run while getty or a login session holds the
//! console keep their diagnostics and harness receipts off its screen (ruling
//! DEV-235): init's shutdown challenge and its late log-unavailable notice go to
//! the serial line only, and a supervised getty reports its own error to its
//! service log, not the login screen.
use std::fs;
use std::path::Path;

fn source(relative: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(relative))
        .unwrap_or_else(|e| panic!("{relative}: {e}"))
}

/// The text from `marker` to the end of its brace-delimited body.
fn item<'a>(text: &'a str, marker: &str) -> &'a str {
    let start = text.find(marker).unwrap_or_else(|| panic!("{marker} missing"));
    let open = start + text[start..].find('{').expect("body");
    let mut depth = 0usize;
    for (offset, c) in text[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &text[start..open + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("{marker}: unbalanced body")
}

#[test]
fn init_sends_its_late_receipts_and_notices_to_serial_only() {
    let init = source("userspace/programs/src/init_services.rs");
    let nonce = item(&init, "fn prepare_shutdown_nonce(");
    assert!(!nonce.contains("print!(") && !nonce.contains("println!("),
        "the shutdown nonce is printed on the console, where a held login screen shows it");
    assert!(nonce.contains("to_serial("), "the shutdown nonce no longer reaches serial");
    let start = init.find("log unavailable; starting anyway").expect("log-unavailable notice");
    let line = &init[init[..start].rfind('\n').unwrap_or(0)..start];
    assert!(line.contains("to_serial("),
        "the late log-unavailable notice is printed on the console: {}", line.trim());
}

#[test]
fn a_supervised_getty_reports_its_error_to_its_log_only() {
    let getty = source("userland/crates/bu-login/src/getty.rs");
    let main = item(&getty, "fn main(");
    let failure = item(main, "if let Err(e) = run(");
    assert!(failure.contains("None => eprintln!"),
        "getty writes its error to the terminal even when its service log copy exists");
}
