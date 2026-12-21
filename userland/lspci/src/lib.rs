//! lspci(8), pcilib(7). K20 supplies raw configuration bytes and a
//! separate address-to-driver map (kernel/src/fs/procfs/bus.rs).
#![forbid(unsafe_code)]
mod config;
use bu_opt::{Arg::Flag, Spec};
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

const HELP: &str = "Usage: lspci [-v] [-nn] [-k]
List PCI functions in address order. Breenix has no pci.ids database.
  -n    print bare numeric codes
  -nn   put numeric codes in brackets
  -k    include the subsystem and bound driver
  -v    add configuration details and include -k
";

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let diag = bu_diag::Diagnostics("lspci");
    let args: Vec<_> = argv.skip(1).collect();
    let flags = match bu_opt::parse_native(
        &[
            Spec::short_only("verbose", 'v'),
            Spec::short_only("kernel", 'k'),
            Spec::short_only("numeric", 'n'),
            Spec::new("help", None, Flag),
            Spec::new("version", None, Flag),
        ],
        &args,
        false,
        |_| false,
    ) {
        Ok(p) => p,
        Err(msg) => {
            let _ = io::stderr()
                .lock()
                .write_all(&[b"lspci: " as &[u8], msg.as_encoded_bytes(), b"\n"].concat());
            return ExitCode::FAILURE;
        }
    };
    let has = |name| flags.options.iter().any(|o| o.name == name);
    if has("help") {
        return diag.report_help(HELP, 0);
    }
    if has("version") {
        return diag.report_version(env!("CARGO_PKG_VERSION"), 0);
    }
    if !flags.operands.is_empty() {
        return diag.error("unexpected operand", 1);
    }
    let verbose = has("verbose");
    let ids = flags.options.iter().filter(|o| o.name == "numeric").count();
    let root = PathBuf::from(env::var_os("BREENIX_BUS_ROOT").unwrap_or_else(|| "/".into()));
    diag.finish(
        bu_diag::stdout(|out| list(&root, out, ids, verbose, verbose || has("kernel"))),
        0,
    )
}

// K20 names buses and slots with two hex digits and functions with one.
fn list(
    root: &Path,
    out: &mut dyn Write,
    ids: usize,
    verbose: bool,
    kernel: bool,
) -> io::Result<()> {
    let drivers = if kernel {
        fs::read(root.join("proc/breenix/pci-drivers"))?
    } else {
        Vec::new()
    };
    let mut devices = Vec::new();
    for bus in fs::read_dir(root.join("proc/bus/pci"))? {
        let bus = bus?;
        let name = bus.file_name();
        let b = name.as_encoded_bytes();
        if b.len() != 2 || !b.iter().all(u8::is_ascii_hexdigit) {
            continue;
        }
        for slot in fs::read_dir(bus.path())? {
            let slot = slot?;
            let name = slot.file_name();
            if let [x, y, b'.', f @ b'0'..=b'7'] = name.as_encoded_bytes() {
                if x.is_ascii_hexdigit() && y.is_ascii_hexdigit() {
                    let key = [b[0], b[1], b':', *x, *y, b'.', *f];
                    devices.push((key, slot.path()));
                }
            }
        }
    }
    devices.sort_unstable();
    for (address, path) in devices {
        let raw = fs::read(path)?;
        if raw.len() < 64 {
            return Err(io::Error::other("short PCI configuration header"));
        }
        out.write_all(&address)?;
        config::show(out, &raw, ids, verbose, kernel)?;
        if let Some(driver) = drivers
            .split(|&c| c == b'\n')
            .find_map(|line| line.strip_prefix(&address)?.strip_prefix(b" "))
        {
            if driver != b"-" && !driver.is_empty() {
                out.write_all(b"\tKernel driver in use: ")?;
                out.write_all(driver)?;
                writeln!(out)?;
            }
        }
        if verbose {
            writeln!(out)?
        }
    }
    Ok(())
}
