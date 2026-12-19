//! Literal pathname substitution, following util-linux rename(1).
#![forbid(unsafe_code)]

use bu_bytes::ByteSlice;
use bu_diag::{file_error, Diagnostics, Reports};
use bu_opt::{Arg, Spec};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::symlink,
    },
    path::Path,
    process::ExitCode,
};

const HELP: &str = "Usage: rename [OPTION]... FROM TO FILE...
Replace the first literal FROM in each final filename with TO.
A slash in either string selects the entire path. Existing names can be replaced.
  -a, --all       Replace every nonoverlapping match
  -l, --last      Change just the rightmost match
  -s, --symlink   Edit the stored destination of each link
  -n, --no-act    Leave the filesystem alone
  -v, --verbose   Print each change, including previews with -n
  -h, --help      Show this message
  -V, --version   Print the release
";
const OPTIONS: &[Spec] = &[
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
    Spec::new("symlink", Some('s'), Arg::Flag),
    Spec::new("no-act", Some('n'), Arg::Flag),
    Spec::new("verbose", Some('v'), Arg::Flag),
    Spec::new("all", Some('a'), Arg::Flag),
    Spec::new("last", Some('l'), Arg::Flag),
];

#[derive(Default)]
struct Options {
    link: bool,
    preview: bool,
    verbose: bool,
    all: bool,
    last: bool,
}

impl Options {
    fn replace(&self, old: &[u8], from: &[u8], to: &[u8]) -> OsString {
        let start = if from.contains(&b'/') || to.contains(&b'/') {
            0
        } else {
            old.iter().rposition(|&b| b == b'/').map_or(0, |at| at + 1)
        };
        let (prefix, name) = old.split_at(start);
        let mut new = prefix.to_vec();
        let mut pos = 0;
        if from.is_empty() {
            if self.last {
                new.extend_from_slice(name);
                pos = name.len();
            }
            new.extend_from_slice(to);
            if self.all {
                for (i, u) in name.unit_indices() {
                    pos = i + u.width();
                    new.extend_from_slice(&name[i..pos]);
                    new.extend_from_slice(to);
                }
            }
        } else {
            let matches = name
                .unit_indices()
                .map(|(i, _)| i)
                .filter(|&i| name[i..].starts_with(from) && name.is_boundary(i + from.len()));
            let mut change = |i| {
                if i >= pos {
                    new.extend_from_slice(&name[pos..i]);
                    new.extend_from_slice(to);
                    pos = i + from.len();
                }
            };
            if self.last {
                if let Some(i) = matches.last() {
                    change(i)
                }
            } else {
                for i in matches {
                    change(i);
                    if !self.all {
                        break;
                    }
                }
            }
        }
        new.extend_from_slice(&name[pos..]);
        OsString::from_vec(new)
    }

    fn apply(
        &self,
        file: &OsStr,
        from: &[u8],
        to: &[u8],
        out: &mut Reports,
    ) -> Result<bool, OsString> {
        let meta = fs::symlink_metadata(file)
            .map_err(|e| OsString::from(format!("not accessible: {}", file_error(&e))))?;
        let target;
        let old = if self.link {
            if !meta.is_symlink() {
                return Err("not a symbolic link".into());
            }
            target = fs::read_link(file).map_err(|e| OsString::from(file_error(&e)))?;
            target.as_os_str()
        } else {
            file
        };
        let new = self.replace(old.as_bytes(), from, to);
        if new == old {
            return Ok(false);
        }
        if !self.preview {
            if self.link {
                retarget(Path::new(file), &new).map_err(|e| OsString::from(file_error(&e)))?;
            } else {
                fs::rename(file, &new).map_err(|e| {
                    let mut msg = OsString::from("rename to ");
                    msg.push(&new);
                    msg.push(format!(" failed: {}", file_error(&e)));
                    msg
                })?;
            }
        }
        if self.verbose {
            if self.link {
                out.bytes(&[file.as_bytes(), b": "]);
            }
            out.bytes(&[
                b"\x60",
                old.as_bytes(),
                b"' -> \x60",
                new.as_bytes(),
                b"'\n",
            ]);
        }
        Ok(true)
    }
}

// Stage the new link in the same directory. A failed symlink or rename
// leaves the existing destination intact, even for a dangling link.
fn retarget(file: &Path, new: &OsStr) -> io::Result<()> {
    let mut bytes = [0; 8];
    let mut rest = &mut bytes[..];
    while !rest.is_empty() {
        let n = bu_sys::random_bytes(rest)?;
        if n == 0 {
            return Err(io::Error::other("no random bytes"));
        }
        rest = &mut rest[n..];
    }
    let temp = file.with_file_name(format!(".rename-{:016x}", u64::from_ne_bytes(bytes)));
    symlink(new, &temp)?;
    if let Err(e) = fs::rename(&temp, file) {
        let _ = fs::remove_file(temp);
        return Err(e);
    }
    Ok(())
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("rename");
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    let mut opts = Options::default();
    for o in parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            "symlink" => opts.link = true,
            "verbose" => opts.verbose = true,
            "no-act" => opts.preview = true,
            "all" => opts.all = true,
            "last" => opts.last = true,
            _ => unreachable!(),
        }
    }
    if opts.all && opts.last {
        return diag.usage("--all and --last are mutually exclusive", 1);
    }
    if parsed.operands.len() < 3 {
        return diag.usage("not enough arguments", 1);
    }
    let mut changed = false;
    let mut failed = false;
    let mut out = Reports::default();
    let operands = parsed.operands;
    for file in &operands[2..] {
        match opts.apply(
            file,
            operands[0].as_bytes(),
            operands[1].as_bytes(),
            &mut out,
        ) {
            Ok(done) => changed |= done,
            Err(e) => {
                failed = true;
                if let Ok(mut err) = bu_io::stderr() {
                    let _ = err.write_all(
                        &[b"rename: ", file.as_bytes(), b": ", e.as_bytes(), b"\n"].concat(),
                    );
                }
            }
        }
    }
    let status = match (changed, failed) {
        (true, false) => 0,
        (false, true) => 1,
        (true, true) => 2,
        (false, false) => 4,
    };
    out.finish(&diag, status.into())
}
