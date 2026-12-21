#![forbid(unsafe_code)]
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

const HELP: &str = "Usage: updatedb [OPTION]...
Build a LOCATE02 pathname index.
  --localpaths PATHS        Scan these space-separated roots.
  --prunepaths PATHS        Exclude matching directories and their descendants.
  --output FILE             Replace FILE with the completed database.
  --help                    Show this summary.
  --version                 Print the release.
";

const OPTIONS: &[Spec] = &[
    Spec::new("localpaths", None, Arg::Required),
    Spec::new("prunepaths", None, Arg::Required),
    Spec::new("output", None, Arg::Required),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", Some('v'), Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics("updatedb");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    // The reference reads its words in order: --help or --version answers
    // before a later word it does not take, and such a word is refused
    // before a later --help. Only the options ahead of the first operand count.
    let cut = match bu_opt::parse_native(OPTIONS, &args, true, |_| false) {
        Ok(p) => p
            .operands
            .first()
            .and_then(|word| args.iter().position(|a| std::ptr::eq(a.as_os_str(), *word)))
            .unwrap_or(args.len()),
        Err(_) => args.len(),
    };
    let (ahead, error) = bu_opt::getopt_partial(OPTIONS, &args[..cut]);
    for o in &ahead.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    if let Err(e) = error {
        return match unknown(&args[..cut]) {
            Some(word) => invalid(&diag, word),
            None => diag.usage_os(&e, 1),
        };
    }
    // The reference names any word it does not take, operands included.
    if let Some(word) = args.get(cut) {
        return invalid(&diag, word);
    }
    match run(ahead) {
        Ok(status) => ExitCode::from(status),
        Err(e) => diag.error(e, 1),
    }
}

/// The first option word that names no option, for the reference's wording.
fn unknown(args: &[OsString]) -> Option<&OsStr> {
    args.iter()
        .map(OsString::as_os_str)
        .take_while(|a| a.as_bytes() != b"--")
        .find(|a| match a.as_bytes() {
            [b'-', b'-', word @ ..] => bu_opt::long_option(OPTIONS, word).is_err(),
            [b'-', flags @ ..] => !flags.is_empty() && flags.iter().any(|&c| c != b'v'),
            _ => false,
        })
}

fn invalid(diag: &bu_diag::Diagnostics, word: &OsStr) -> ExitCode {
    let mut reason = OsString::from("invalid option ");
    reason.push(word);
    diag.usage_os(&reason, 1)
}

use bu_regex::Regex;
use bu_walk::{Disk, Event, FileSystem, Node};
use std::{
    ffi::OsStr,
    fs,
    io::BufWriter,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    path::{Path, PathBuf},
};

struct Scan(Vec<Regex>);

impl Scan {
    fn skip(&self, path: &Path) -> bool {
        self.0.iter().any(|re| {
            re.is_match_bytes(path.as_os_str().as_bytes())
                .unwrap_or(false)
        })
    }
}

impl FileSystem for Scan {
    fn stat(&self, path: &Path, follow: bool) -> io::Result<Node> {
        Disk.stat(path, follow)
    }
    fn children(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        if self.skip(path) {
            Ok(Vec::new())
        } else {
            Disk.children(path)
        }
    }
}

fn paths(s: &OsStr) -> impl Iterator<Item = &[u8]> {
    s.as_bytes()
        .split(u8::is_ascii_whitespace)
        .filter(|b| !b.is_empty())
}

// LOCATE02 stores the change in shared prefix length, relative to
// the preceding pair of names. Long differences use a signed BE word.

fn encode(mut out: impl Write, names: &[PathBuf]) -> io::Result<()> {
    out.write_all(b"\0LOCATE02\0")?;
    let mut prior: &[u8] = b"";
    let mut shared = 0i32;
    for path in names {
        let name = path.as_os_str().as_bytes();
        let n = prior
            .iter()
            .zip(name)
            .take_while(|(a, b)| a == b)
            .count()
            .min(i16::MAX as usize);
        let delta = n as i32 - shared;
        if (-127..=127).contains(&delta) {
            out.write_all(&[delta as u8])?
        } else {
            out.write_all(&[128])?;
            out.write_all(&(delta as i16).to_be_bytes())?
        }
        out.write_all(&name[n..])?;
        out.write_all(&[0])?;
        shared = n as i32;
        prior = name;
    }
    out.flush()
}

fn run(p: Parsed) -> io::Result<u8> {
    let mut local = std::env::var_os("LOCALPATHS").unwrap_or_else(|| "/".into());
    let mut prune = std::env::var_os("PRUNEPATHS")
        .unwrap_or_else(|| "/tmp /usr/tmp /var/tmp /afs /proc /sys /dev".into());
    let mut dest = PathBuf::from("/var/cache/locate/locatedb");
    for o in p.options {
        let value = o.value.unwrap();
        match o.name {
            "localpaths" => local = value.into(),
            "prunepaths" => prune = value.into(),
            "output" => dest = value.into(),
            _ => unreachable!(),
        }
    }
    let mut skip = Vec::new();
    for path in paths(&prune) {
        let re = [b"^".as_slice(), bu_regex::emacs(path).as_slice(), b"$"].concat();
        skip.push(
            Regex::new_bytes(
                &re,
                bu_regex::Options {
                    extended: false,
                    ..Default::default()
                },
            )
            .map_err(|_| io::Error::other("invalid prune expression"))?,
        )
    }
    let scan = Scan(skip);
    let mut names = Vec::new();
    for name in paths(&local) {
        let start = Path::new("/").join(OsStr::from_bytes(name));
        bu_walk::walk(
            &scan,
            &start,
            Default::default(),
            |path, event| match event {
                Ok(Event::Enter) if !scan.skip(path) => names.push(path.to_owned()),
                Ok(Event::Leaf(_)) => names.push(path.to_owned()),
                Err(e) => {
                    let mut err = io::stderr().lock();
                    let _ = err.write_all(b"/usr/bin/find: '");
                    let _ = err.write_all(if path == start {
                        name
                    } else {
                        path.as_os_str().as_bytes()
                    });
                    let _ = writeln!(err, "': {}", bu_diag::file_error(&e));
                }
                _ => (),
            },
        );
    }
    names.sort_unstable_by(|a, b| {
        let fold = |c: &u8| c.to_ascii_lowercase();
        a.as_os_str()
            .as_bytes()
            .iter()
            .map(fold)
            .cmp(b.as_os_str().as_bytes().iter().map(fold))
            .then(a.cmp(b))
    });
    let temp = dest.with_file_name(format!(".locatedb.{}", std::process::id()));
    let (guard, file) = bu_sys::ScratchFile::create(temp)?;
    encode(BufWriter::new(&file), &names)?;
    file.set_permissions(fs::Permissions::from_mode(0o644))?;
    file.sync_all()?;
    fs::rename(guard.path(), dest)?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::main;
    use std::process::ExitCode;

    fn status(args: &[&str]) -> ExitCode {
        main(["updatedb"].iter().chain(args).map(Into::into))
    }

    /// The reference reads its words in order (manual probe in the pinned
    /// image; suite cases operand and operand-help pin the refusals).
    #[test]
    fn help_and_version_answer_before_a_later_word_they_do_not_take() {
        assert_eq!(status(&["--help", "extra"]), ExitCode::SUCCESS);
        assert_eq!(status(&["--version", "extra"]), ExitCode::SUCCESS);
        assert_eq!(status(&["--help", "--bogus"]), ExitCode::SUCCESS);
        assert_eq!(status(&["extra", "--help"]), ExitCode::from(1));
        assert_eq!(status(&["--bogus", "--version"]), ExitCode::from(1));
    }
}
