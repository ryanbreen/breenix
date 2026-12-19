#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::process::ExitCode;
const HELP: &str = "Usage: head [OPTION]... [FILE]...
  -NUM first counts lines. Append b, k, m, or c for blocks, KiB, MiB, or bytes.
  -n --lines=N  Count records   -c --bytes=N  Count bytes
  -q --quiet --silent  Hide headings   -v --verbose  Always show headings
  -z --zero-terminated  Separate records with NUL
Print the first ten lines by default. A negative count omits that much from the end.
  --help  Show usage
  --version  Show the release
";
const OPTIONS: &[Spec] = &[
    Spec::new("bytes", Some('c'), Arg::Required),
    Spec::new("lines", Some('n'), Arg::Required),
    Spec::new("quiet", Some('q'), Arg::Flag),
    Spec::new("silent", None, Arg::Flag),
    Spec::new("verbose", Some('v'), Arg::Flag),
    Spec::new("zero-terminated", Some('z'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let name = "head";
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let mut args: Vec<_> = argv.skip(1).collect();
    // Only argv[1] admits this syntax. Keep later options in command order.
    if let Some(body) = args
        .first()
        .and_then(|w| w.to_str())
        .and_then(|s| s.strip_prefix('-'))
    {
        let (digits, flags) = body.split_at(body.bytes().take_while(u8::is_ascii_digit).count());
        if !digits.is_empty() && flags.bytes().all(|c| b"bkmlcqv".contains(&c)) {
            let mut unit = 'n';
            let mut scale = "";
            let mut headers = String::new();
            for flag in flags.chars() {
                match flag {
                    'q' | 'v' => headers.push(flag),
                    'l' => unit = 'n',
                    'c' => unit = 'c',
                    other => {
                        unit = 'c';
                        scale = match other {
                            'b' => "b",
                            'k' => "K",
                            _ => "M",
                        };
                    }
                }
            }
            args[0] = format!("-{headers}{unit}{digits}{scale}").into();
        }
    }
    let parsed = match bu_opt::getopt_long(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage(e, 1),
    };
    for opt in &parsed.options {
        match opt.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    let files = parsed.operands;

    let mut files = files;
    if files.is_empty() {
        files.push(OsStr::new("-"))
    }
    let mut headers = files.len() > 1;
    let mut bytes = false;
    let mut delimiter = b'\n';
    let mut count = 10;
    let mut special = false;

    for o in parsed.options {
        match o.name {
            "quiet" | "silent" => headers = false,
            "verbose" => headers = true,
            "zero-terminated" => delimiter = 0,
            "bytes" | "lines" => {
                bytes = o.name == "bytes";
                let Some(s) = o.value.unwrap().to_str() else {
                    return diag.error(
                        format!("invalid count: {}", bu_quote::diagnostic(o.value.unwrap())),
                        1,
                    );
                };
                special = s.starts_with('-');
                let digits = s.strip_prefix(['-', '+']).unwrap_or(s);
                count = match digits.parse::<usize>().ok().or_else(|| {
                    if let Some(suffix) = digits.strip_prefix('0') {
                        if bu_fmt::BlockSize::parse(&format!("1{suffix}")).is_some()
                            && !suffix.starts_with(|c: char| c.is_ascii_digit())
                        {
                            return Some(0);
                        }
                    }
                    match bu_fmt::BlockSize::parse(digits) {
                        Some(bu_fmt::BlockSize::Fixed(n, _)) => n.get().try_into().ok(),
                        _ => None,
                    }
                }) {
                    Some(n) => n,
                    None => {
                        let unit = if bytes { "bytes" } else { "lines" };
                        return diag.error(format!("invalid number of {unit}: ‘{s}’"), 1);
                    }
                };
            }

            _ => {}
        }
    }
    let mut failed = false;
    let result = bu_diag::stdout(|out| {
        let mut first = true;
        for file in files {
            // Unbuffered, since whoever shares this descriptor reads the rest.
            let opened = if file == "-" {
                io::stdin().as_fd().try_clone_to_owned().map(File::from)
            } else {
                File::open(file)
            };
            let mut input = match opened {
                Ok(f) => f,
                Err(e) => {
                    diag.error(
                        format!(
                            "cannot open {} for reading: {}",
                            label(file),
                            bu_diag::file_error(&e)
                        ),
                        1,
                    );
                    failed = true;
                    continue;
                }
            };
            if headers {
                if !first {
                    writeln!(out)?
                }
                first = false;
                out.write_all(b"==> ")?;
                out.write_all(if file == "-" {
                    b"'standard input'"
                } else {
                    file.as_encoded_bytes()
                })?;
                out.write_all(b" <==\n")?
            }
            let mut buf = [0; 32768];
            let mut held = VecDeque::new();
            let mut records = 0usize;
            let mut unused = 0;
            while special || records < count {
                // A pipe cannot take bytes back, so a byte count stops at its end.
                let want = if bytes && !special {
                    buf.len().min(count - records)
                } else {
                    buf.len()
                };
                let block = match input.read(&mut buf[..want]) {
                    Ok(0) => break,
                    Ok(n) => &buf[..n],
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        diag.error(
                            format!("error reading {}: {}", label(file), bu_diag::file_error(&e)),
                            1,
                        );
                        failed = true;
                        break;
                    }
                };
                let mut used = 0;
                for &b in block {
                    used += 1;
                    if bytes || b == delimiter {
                        records += 1
                    }
                    if special {
                        held.push_back(b);
                        if bytes || b == delimiter {
                            while records > count {
                                let byte = held.pop_front().unwrap();
                                out.write_all(&[byte])?;
                                if bytes || byte == delimiter {
                                    records -= 1
                                }
                            }
                        }
                    } else if records == count {
                        break;
                    }
                }
                if !special {
                    out.write_all(&block[..used])?
                }
                unused = block.len() - used
            }
            if special && !bytes && held.back().is_some_and(|&b| b != delimiter) && records >= count
            {
                while let Some(b) = held.pop_front() {
                    out.write_all(&[b])?;
                    if b == delimiter {
                        break;
                    }
                }
            }
            // Leave a seekable input just after the output. Pipes refuse this.
            unused += held.len();
            if unused > 0 {
                let _ = input.seek_relative(-(unused as i64));
            }
        }
        Ok(())
    });
    diag.finish(result, failed.into())
}
use std::{
    collections::VecDeque,
    ffi::OsStr,
    fs::File,
    io::{self, Read, Seek, Write},
    os::fd::AsFd,
};
fn label(file: &OsStr) -> String {
    if file == "-" {
        "standard input".into()
    } else {
        bu_quote::diagnostic(file)
    }
}
