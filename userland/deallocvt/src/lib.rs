//! deallocvt(1). Reserve VT 0 for the untargeted release (console contract §4.1).
#![forbid(unsafe_code)]
use bu_vt as vt;
use std::process::ExitCode;

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let p = vt::options(
        "deallocvt",
        env!("CARGO_PKG_VERSION"),
        &args,
        [vt::DEVICE],
        "[-C DEV] [N ...]
Free named unused terminals, or every unused terminal when none are named.
  -C, --console=DEV  Issue requests through DEV",
    );
    // Check the whole list before any screen or history is discarded.
    let mut numbers: Vec<_> = p
        .operands
        .iter()
        .map(|s| vt::number("deallocvt", s, false))
        .collect();
    if numbers.is_empty() {
        numbers.push(0)
    }
    let fd = vt::control(p.options.last().and_then(|o| o.value));
    let mut status = ExitCode::SUCCESS;
    for n in numbers {
        if let Err(e) = vt::release(&fd, n) {
            status = bu_diag::Diagnostics("deallocvt")
                .error(format_args!("tty{n}: {}", bu_diag::file_error(&e)), 1);
        }
    }
    status
}
