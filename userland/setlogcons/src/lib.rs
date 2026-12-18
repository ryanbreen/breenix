//! setlogcons(8). Only the screen destination changes (contract §1.3).
use bu_vt as vt;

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
        [word] => vt::number("setlogcons", word, true),
        _ => {
            eprintln!("setlogcons: expected at most one terminal number");
            std::process::exit(1)
        }
    };
    let fd = vt::control("setlogcons", p.options.last().and_then(|o| o.value));
    vt::checked("setlogcons", format!("tty{n}"), vt::set_log(&fd, n));
    std::process::ExitCode::SUCCESS
}
