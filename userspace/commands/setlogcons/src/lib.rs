//! setlogcons(8). Only the screen destination changes (contract §1.3).
use bu_vt as vt;
use std::io::Write;

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let p = vt::options(
        "setlogcons",
        env!("CARGO_PKG_VERSION"),
        &args,
        [vt::DEVICE],
        "[-C DEV] [N]
Send kernel messages to terminal N. Omit N or use 0 to follow the display.
  -C, --console=DEV  Issue the request through DEV",
    );
    let n = match p.operands.as_slice() {
        [] => 0,
        [word] if too_big(word.as_encoded_bytes()) => {
            let msg = [b"setlogcons: Argument is too big: ", word.as_encoded_bytes(), b"\n"];
            let _ = std::io::stderr().lock().write_all(&msg.concat());
            std::process::exit(65)
        }
        [word] => vt::number("setlogcons", word, true),
        _ => {
            eprintln!("setlogcons: expected at most one terminal number");
            std::process::exit(1)
        }
    };
    let fd = vt::control(p.options.last().and_then(|o| o.value));
    vt::checked("setlogcons", format!("tty{n}"), vt::set_log(&fd, n));
    std::process::ExitCode::SUCCESS
}

/// A decimal number that cannot name a terminal in one byte. The reference
/// refuses one with status 65 before it looks for a console (case overflow).
fn too_big(word: &[u8]) -> bool {
    let digits = word.iter().position(|&b| b != b'0').map_or(&word[..0], |i| &word[i..]);
    !word.is_empty()
        && word.iter().all(u8::is_ascii_digit)
        && (digits.len() > 3 || digits.iter().fold(0u16, |n, &b| n * 10 + u16::from(b - b'0')) > 255)
}
