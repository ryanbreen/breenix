//! look(1) — find dictionary entries by prefix.
#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::process::ExitCode;
const HELP: &str = r#"Usage: look [OPTION]... STRING [FILE]
Print matching lines from a sorted file. Without FILE use WORDLIST or
/usr/share/dict/words, enabling dictionary order and case folding.
Exit with status 1 for no match or a file error.
  -d, --alphanum  Compare letters, numbers, and blanks.
  -f, --ignore-case  Ignore letter case.
  -a, --alternative  Select /usr/share/dict/web2.
  -t, --terminate CHAR  End the key just after the first CHAR.
  --help  Show usage    --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::new("alphanum", Some('d'), Arg::Flag),
    Spec::new("ignore-case", Some('f'), Arg::Flag),
    Spec::new("alternative", Some('a'), Arg::Flag),
    Spec::new("terminate", Some('t'), Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("look");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }

    let [key, rest @ ..] = parsed.operands.as_slice() else {
        return diag.usage("missing search string", 2);
    };
    if rest.len() > 1 {
        return diag.usage("too many arguments", 2);
    }
    let mut dictionary = rest.is_empty();
    let mut fold = dictionary;
    let mut alt = false;
    let mut end = None;
    for o in parsed.options {
        match o.name {
            "alphanum" => dictionary = true,
            "ignore-case" => fold = true,
            "alternative" => alt = true,
            "terminate" => end = o.value.unwrap().as_bytes().units().next(),
            _ => {}
        }
    }
    let default = if alt {
        "/usr/share/dict/web2".into()
    } else {
        std::env::var_os("WORDLIST").unwrap_or_else(|| "/usr/share/dict/words".into())
    };
    let file = rest.first().copied().unwrap_or(&default);
    let input = match std::fs::File::open(file) {
        Ok(f) => BufReader::new(f),
        // The reference names the file by its exact bytes and exits 1
        // (bcapture, util-linux 2.41.5).
        Err(e) => {
            use std::io::Write;
            use std::os::unix::ffi::OsStrExt;
            let mut err = std::io::stderr().lock();
            let _ = err
                .write_all(b"look: ")
                .and_then(|_| err.write_all(file.as_bytes()))
                .and_then(|_| writeln!(err, ": {}", bu_diag::file_error(&e)));
            return ExitCode::from(1);
        }
    };
    let accept = |u: &Unit| {
        !dictionary
            || u.scalar()
                .is_some_and(|c| c.is_alphanumeric() || matches!(c, ' ' | '\t'))
    };
    let mut raw = key.as_bytes();
    if let Some((i, u)) = raw.unit_indices().find(|(_, u)| Some(*u) == end) {
        raw = &raw[..i + u.width()];
    }
    let prefix: Vec<_> = raw.units().filter(accept).collect();
    let mut found = false;
    let result = bu_io::stdout(|out| {
        for line in input.split(b'\n') {
            let line = line?;
            let mut chars = line.units().filter(accept);
            if prefix.iter().all(|u| {
                chars.next().is_some_and(|v| {
                    v.equal(*u, |a, b| {
                        a == b || fold && a.to_lowercase().eq(b.to_lowercase())
                    })
                })
            }) {
                found = true;
                out.write_all(&line)?;
                writeln!(out)?;
            } else if found {
                break;
            }
        }
        Ok(())
    });
    diag.finish(result, u8::from(!found))
}
use bu_bytes::{ByteSlice, Unit};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::ffi::OsStrExt,
};
