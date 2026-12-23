//! man-recode(1): convert manual pages to another character set, in place or
//! into new files.
#![forbid(unsafe_code)]
use bu_man::{
    command::{self, Command, Values},
    encoding::{self, Failure, Missing},
    page,
};
use bu_opt::{Arg::*, Spec};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::ExitCode,
};

const NAME: &str = "man-recode";
const COMMAND: Command = Command {
    name: NAME,
    version: env!("CARGO_PKG_VERSION"),
    synopsis: "man-recode [OPTION...] -t CODE {--suffix=SUFFIX | --in-place} FILE...",
    help: "\
Convert the manual pages in FILEs to the character set CODE. A compressed
page's result is not compressed, and has no compression suffix in its name.

  -d, --debug           accepted for compatibility
      --in-place        replace each file with its result
  -q, --quiet           do not report text that no set fits
      --suffix=SUFFIX   write each result to the file's name with SUFFIX
  -t, --to-code=CODE    the set to write, with //IGNORE or //TRANSLIT
  -?, --help            show this help and exit
      --usage           show the synopsis and exit
  -V, --version         show the version and exit
",
    options: &[
        Spec::new("debug", Some('d'), Flag),
        Spec::new("in-place", None, Flag),
        Spec::new("quiet", Some('q'), Flag),
        Spec::new("suffix", None, Required),
        Spec::new("to-code", Some('t'), Required),
        Spec::new("help", Some('?'), Flag),
        Spec::new("usage", None, Flag),
        Spec::new("version", Some('V'), Flag),
    ],
};

/// The page's text in the new set. Text in no known set keeps its bytes when
/// the new set is UTF-8. Nothing is left out unless `to` asks for it.
fn recode(text: &[u8], to: &str) -> Result<Vec<u8>, Failure> {
    match encoding::convert(text, &["UTF-8"], to, Missing::Refuse, |_| ()) {
        Err(Failure::Invalid { .. }) if encoding::base(to).eq_ignore_ascii_case("UTF-8") => {
            Ok(text.to_vec())
        }
        other => other,
    }
}

/// Make a file that must not exist yet, and fill it. A failure leaves none.
fn create(path: &Path, fill: impl FnOnce(File) -> io::Result<()>) -> io::Result<()> {
    let result = fill(File::create_new(path)?);
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}

/// Put `text` in place of `path`, whole or not at all, with the mode `like`
/// has.
fn replace(path: &Path, like: &Path, text: &[u8]) -> io::Result<()> {
    let mut name = OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(format!(".{}", std::process::id()));
    let temporary = path.with_file_name(name);
    let result = File::create_new(&temporary)
        .and_then(|mut file| file.write_all(text))
        .and_then(|()| fs::set_permissions(&temporary, fs::metadata(like)?.permissions()))
        .and_then(|()| fs::rename(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn report(parts: &[&[u8]]) {
    command::report(NAME, &command::message(parts));
}

/// Convert one file. The error is the status to end with.
fn file(name: &OsStr, to: &str, suffix: Option<&OsStr>, quiet: bool) -> Result<bool, u8> {
    // A link's target is converted, and the link stays. The target's name,
    // and not the link's, tells whether it is compressed.
    let opened = fs::canonicalize(name).and_then(|target| Ok((page::read(&target)?, target)));
    let Ok((text, target)) = opened else {
        report(&[b"can't open ", name.as_bytes()]);
        return Err(bu_diag::FAILURE);
    };
    let text = match recode(&text, to) {
        Ok(text) => text,
        Err(failure) => {
            if !quiet || matches!(failure, Failure::Unsupported { .. }) {
                report(&[name.as_bytes(), b": ", failure.to_string().as_bytes()]);
            }
            return Ok(false);
        }
    };
    let result = if let Some(suffix) = suffix {
        let mut path = OsStr::from_bytes(page::uncompressed(name.as_bytes()).0).to_owned();
        path.push(suffix);
        let path = PathBuf::from(path);
        create(&path, |mut file| file.write_all(&text)).map_err(|e| (path, e))
    } else {
        let path = PathBuf::from(OsStr::from_bytes(
            page::uncompressed(target.as_os_str().as_bytes()).0,
        ));
        let result = if path == target {
            replace(&path, &target, &text)
        } else {
            // The name without the suffix may be another page's.
            create(&path, |_| replace(&path, &target, &text))
                .and_then(|()| fs::remove_file(&target))
        };
        result.map_err(|e| (path, e))
    };
    result.map(|()| true).map_err(|(path, e)| {
        report(&[
            b"can't write ",
            path.as_os_str().as_bytes(),
            b": ",
            bu_diag::file_error(&e).as_bytes(),
        ]);
        bu_diag::FAILURE
    })
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match COMMAND.parse(&args) {
        Ok(parsed) => parsed,
        Err(status) => return status,
    };
    let suffix = parsed.last("suffix");
    if suffix.is_some() && parsed.has("in-place") {
        return COMMAND.usage("--suffix and --in-place are mutually exclusive");
    }
    if parsed.operands.is_empty() {
        return COMMAND.operands();
    }
    let Some(to) = parsed.last("to-code") else {
        return COMMAND.usage("must specify an output encoding");
    };
    if suffix.is_none() && !parsed.has("in-place") {
        return COMMAND.usage("must use either --suffix or --in-place");
    }
    let to = to.to_string_lossy();
    // Find out that a set is unknown before touching any file.
    if let Err(failure) = encoding::convert(b"", &["UTF-8"], &to, Missing::Refuse, |_| ()) {
        report(&[failure.to_string().as_bytes()]);
        return ExitCode::FAILURE;
    }
    let mut status = 0;
    for name in &parsed.operands {
        match file(name, &to, suffix, parsed.has("quiet")) {
            Ok(true) => (),
            Ok(false) => status = bu_diag::FAILURE,
            Err(status) => return status.into(),
        }
    }
    status.into()
}
