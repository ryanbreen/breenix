//! Resolve and display path components as in util-linux namei(1).
#![forbid(unsafe_code)]

use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::PathBuf,
    process::ExitCode,
};

const HELP: &str = "Usage: namei [OPTION]... PATH...
Show each component of each path. Indentation marks symbolic link expansions.
  -l, --long         Combine -m, -o, and -v
  -m, --modes        Include the read, write, and execute bits
  -o, --owners       Add the user and group
  -v, --vertical     Align details in fixed columns
  -n, --nosymlinks   Suppress link expansions
  -x, --mountpoints  Mark filesystem roots with D
  -h, --help         Show usage
  -V, --version      Print the release
";
const OPTIONS: &[Spec] = &[
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
    Spec::new("long", Some('l'), Arg::Flag),
    Spec::new("modes", Some('m'), Arg::Flag),
    Spec::new("owners", Some('o'), Arg::Flag),
    Spec::new("vertical", Some('v'), Arg::Flag),
    Spec::new("nosymlinks", Some('n'), Arg::Flag),
    Spec::new("mountpoints", Some('x'), Arg::Flag),
];

#[derive(Default)]
struct Listing {
    modes: bool,
    owners: bool,
    vertical: bool,
    no_links: bool,
    mounts: bool,
    user_width: usize,
    group_width: usize,
}

struct Row {
    depth: usize,
    name: OsString,
    mode: String,
    owner: OsString,
    group: OsString,
    target: Option<PathBuf>,
    error: Option<String>,
}

#[derive(Default)]
struct Resolution {
    path: PathBuf,
    rows: Vec<Row>,
    expanded: usize,
}

impl Listing {
    fn walk(&mut self, result: &mut Resolution, input: &OsStr, depth: usize) -> bool {
        let bytes = input.as_bytes();
        // Keep explicit "." and "..", which Path::components would fold.
        let root = bytes.starts_with(b"/").then_some(&b"/"[..]);
        for part in root
            .into_iter()
            .chain(bytes.split(|&c| c == b'/').filter(|s| !s.is_empty()))
        {
            let name = OsStr::from_bytes(part);
            let path = result.path.join(name);
            let mut row = Row {
                depth,
                name: name.into(),
                mode: String::new(),
                owner: OsString::new(),
                group: OsString::new(),
                target: None,
                error: None,
            };
            let info = fs::symlink_metadata(&path).and_then(|m| {
                if m.is_symlink() {
                    row.target = Some(fs::read_link(&path)?);
                }
                Ok(m)
            });
            let meta = match info {
                Ok(meta) => meta,
                Err(e) => {
                    row.error = Some(bu_diag::file_error(&e));
                    result.rows.push(row);
                    return false;
                }
            };
            row.mode = bu_sys::mode_string(meta.mode());
            if self.mounts
                && meta.is_dir()
                && fs::metadata(path.join(".."))
                    .is_ok_and(|parent| parent.dev() != meta.dev() || parent.ino() == meta.ino())
            {
                row.mode.replace_range(..1, "D");
            }
            if !self.modes {
                row.mode.truncate(1)
            }
            if self.owners {
                row.owner =
                    bu_sys::owner_name(meta.uid()).unwrap_or_else(|| meta.uid().to_string().into());
                row.group =
                    bu_sys::group_name(meta.gid()).unwrap_or_else(|| meta.gid().to_string().into());
                self.user_width = self.user_width.max(row.owner.len());
                self.group_width = self.group_width.max(row.group.len());
            }
            let target = row.target.clone().filter(|_| !self.no_links);
            result.rows.push(row);
            if let Some(target) = target {
                // A relative link starts in its containing directory. An
                // absolute target resets the path on its initial slash.
                result.expanded += 1;
                if result.expanded > 20 || !self.walk(result, target.as_os_str(), depth + 1) {
                    return false;
                }
            } else {
                result.path = path;
            }
        }
        !bytes.is_empty() && (!bytes.ends_with(b"/") || result.path.is_dir())
    }

    fn print(&self, out: &mut impl Write, input: &OsStr, result: &Resolution) -> io::Result<()> {
        if input.is_empty() {
            return Ok(());
        }
        out.write_all(b"f: ")?;
        out.write_all(input.as_bytes())?;
        writeln!(out)?;
        for row in &result.rows {
            let indent = row.depth * 2;
            if let Some(reason) = &row.error {
                let width = if self.modes { 10 } else { 1 };
                let extra = if self.owners {
                    self.user_width + self.group_width + 2
                } else {
                    0
                };
                let margin = usize::from(!self.vertical);
                bu_io::pad(out, b' ', margin + width + extra + 2 + indent)?;
                out.write_all(row.name.as_bytes())?;
                writeln!(out, " - {reason}")?;
                continue;
            }
            if !self.vertical {
                bu_io::pad(out, b' ', 1 + indent)?;
            }
            write!(out, "{} ", row.mode)?;
            if self.owners {
                for (name, width) in [
                    (&row.owner, self.user_width),
                    (&row.group, self.group_width),
                ] {
                    out.write_all(name.as_bytes())?;
                    bu_io::pad(out, b' ', 1 + width - name.len())?;
                }
            }
            if self.vertical {
                bu_io::pad(out, b' ', indent)?;
            }
            out.write_all(row.name.as_bytes())?;
            if let Some(target) = &row.target {
                out.write_all(b" -> ")?;
                out.write_all(target.as_os_str().as_bytes())?;
            }
            writeln!(out)?;
        }
        Ok(())
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("namei");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    let mut listing = Listing::default();
    for o in parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            "modes" => listing.modes = true,
            "owners" => listing.owners = true,
            "vertical" => listing.vertical = true,
            "long" => {
                listing.modes = true;
                listing.owners = true;
                listing.vertical = true;
            }
            "nosymlinks" => listing.no_links = true,
            "mountpoints" => listing.mounts = true,
            _ => unreachable!(),
        }
    }
    if parsed.operands.is_empty() {
        return diag.usage("pathname argument is missing", 1);
    }
    let mut failed = false;
    // Collect before formatting because all operands share column widths.
    let mut paths = Vec::new();
    for input in parsed.operands {
        let mut result = Resolution::default();
        failed |= !listing.walk(&mut result, input, 0);
        if result.expanded > 20 {
            if let Ok(mut err) = bu_io::stderr() {
                let _ = err.write_all(
                    &[
                        b"namei: ",
                        input.as_bytes(),
                        b": exceeded limit of symlinks\n",
                    ]
                    .concat(),
                );
            }
        }
        paths.push((input, result));
    }
    diag.finish(
        bu_io::stdout(|out| {
            for (input, result) in paths {
                listing.print(out, input, &result)?;
            }
            Ok(())
        }),
        u8::from(failed),
    )
}
