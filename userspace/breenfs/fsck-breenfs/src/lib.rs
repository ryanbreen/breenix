//! fsck.breenfs(8): the checker of tools/breenfs, under the name and with the options and the
//! exit statuses that fsck(8) knows. It repairs nothing. The kernel does that itself when it
//! mounts the volume, and what it cannot repair is mounted read-only.
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use newest::Newest;
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

#[path = "../../../../tools/breenfs/src/check/mod.rs"]
mod check;
mod newest;
#[path = "../../../../tools/breenfs/src/recovery_space.rs"]
mod recovery_space;

const NAME: &str = "fsck.breenfs";
const HELP: &str = "Usage: fsck.breenfs [-f] DEVICE
Check a BreenFS that is not mounted, and say what is wrong. Nothing is changed.
  -f, --force    Read all data as well, and compare its checksums
  -a, -p, -n, -y Accepted for fsck(8). They change nothing here
  -h, --help     Show this guide
  -V, --version  Show the version
";
const OPTIONS: &[Spec] = &[
    Spec::new("force", Some('f'), Arg::Flag),
    Spec::new("ignored", Some('a'), Arg::Flag),
    Spec::new("ignored", Some('p'), Arg::Flag),
    Spec::new("ignored", Some('n'), Arg::Flag),
    Spec::new("ignored", Some('y'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
/// The statuses of fsck(8).
const UNCORRECTED: u8 = 4;
const NOT_CHECKED: u8 = 8;
const USAGE: u8 = 16;

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::quiet_sigpipe();
    let diag = Diagnostics(NAME);
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(parsed) => parsed,
        Err(e) => return diag.usage_os(&e, USAGE),
    };
    let has = |name| parsed.options.iter().any(|o| o.name == name);
    if has("help") {
        return diag.help(HELP, 0);
    }
    if has("version") {
        return diag.version(env!("CARGO_PKG_VERSION"), 0);
    }
    let [device] = parsed.operands[..] else {
        return diag.usage("expected one device", USAGE);
    };
    let (path, full) = (Path::new(device), has("force"));
    let unchecked = |reason: &str| {
        diag.plain_operand(device, reason);
        ExitCode::from(NOT_CHECKED)
    };
    // What is written during a check looks like damage.
    match bu_probe::refuse_in_use(Some(NAME), path, "unmount it first") {
        Ok(false) => {}
        Ok(true) => return ExitCode::from(NOT_CHECKED),
        Err(e) => return unchecked(&bu_diag::file_error(&e)),
    }
    if let Err(e) = bu_probe::image(path, false) {
        return unchecked(&bu_diag::file_error(&e));
    }
    let mut outcome = check::check(path, full);
    if full && outcome.code != check::EXIT_UNREADABLE {
        let errors = outcome.code == i32::from(UNCORRECTED);
        if let Some((id, detail)) = recovery_space::finding(path, errors) {
            outcome.lines.push(format!("error {id} {detail}"));
            outcome.code = i32::from(UNCORRECTED);
        }
    }
    let mut damaged = match outcome.code {
        // The checker's 1 is for warnings alone, and that of fsck is for a repair.
        0 | 1 => false,
        4 => true,
        _ => return unchecked(outcome.fatal.as_deref().unwrap_or("could not be read")),
    };
    let mut cut = false;
    match newest::look(path) {
        Newest::Mounted => {}
        Newest::Cut(why) => {
            cut = true;
            outcome.lines.push(format!("error {why}"));
        }
        Newest::Lost(why) => {
            damaged = true;
            outcome.lines.push(format!("error {why}"));
        }
    }
    let (status, end) = if damaged {
        (UNCORRECTED, "damaged. Mount it read-only (-o ro), and copy what you need")
    } else if cut {
        (UNCORRECTED, "not clean. A mount gives the state before that entry")
    } else {
        (0, "clean")
    };
    let shown = bu_diag::option_value(device);
    let said = bu_diag::stdout(|out| {
        for line in &outcome.lines {
            writeln!(out, "{line}")?;
        }
        writeln!(out, "{shown}: {end}")
    });
    match said {
        Ok(()) => ExitCode::from(status),
        Err(e) => {
            diag.error(e, NOT_CHECKED);
            ExitCode::from(NOT_CHECKED)
        }
    }
}
