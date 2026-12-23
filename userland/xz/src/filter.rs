//! In-process xz -cdfqQ for the search, comparison, and paging commands,
//! with the limits that XZ_DEFAULTS and XZ_OPT set, as in xz itself.
use super::*;

fn command() -> io::Result<Command> {
    let argv = ["xz", "-cdfqQ"].map(OsString::from);
    Command::parse("xz", argv.into_iter())
        .map_err(|e| io::Error::other(format!("XZ_DEFAULTS or XZ_OPT: {e}")))
}

/// Expand .xz, .lzma, or .lz data, and copy other data unchanged. What
/// precedes a fault in the input is written.
pub fn expand(input: impl Read + Send + 'static, output: impl Write) -> io::Result<()> {
    let cmd = command()?;
    convert(
        input,
        output,
        &cmd,
        &mut Meter::new(u64::MAX),
        Path::new("-"),
    )
}

/// Whether `expand` copies data that begin with these 13 bytes, or with all
/// there are, unchanged.
pub fn is_plain(head: &[u8]) -> bool {
    command().is_ok_and(|cmd| bu_xz::check_format(head, cmd.opt).is_err())
}

/// Report a failure of `expand` in xz's words. A dash is standard input.
pub fn report(name: &OsStr, error: io::Error) {
    // Without a command the memory limit is unknown, and is not the fault.
    let cmd = command().unwrap_or_default();
    Run {
        name: "xz",
        cmd: &cmd,
        meter: Meter::new(u64::MAX),
        totals: Totals::default(),
        status: 0,
    }
    .diagnose(name, error);
}
