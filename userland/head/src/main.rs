use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::process::ExitCode;
const HELP: &str = "Usage: head [OPTION]... [FILE]...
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
fn main() -> ExitCode {
    let name = "head";
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let mut args = args;
    if let Some(first) = args.first_mut() {
        if let Some(num) = first
            .to_str()
            .and_then(|s| s.strip_prefix('-'))
            .filter(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
        {
            *first = format!("-n{num}").into()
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
                let s = o.value.unwrap().to_string_lossy();
                special = s.starts_with('-');
                let digits = s.strip_prefix(['-', '+']).unwrap_or(&s);
                count =
                    match digits.parse::<usize>().ok().or_else(|| {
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
    let result = bu_io::stdout(|out| {
        let mut first = true;
        for file in files {
            let mut input: Box<dyn BufRead> = if file == "-" {
                Box::new(io::stdin().lock())
            } else {
                match File::open(file) {
                    Ok(f) => Box::new(BufReader::new(f)),
                    Err(e) => {
                        diag.error(
                            format!(
                                "cannot open '{}' for reading: {}",
                                file.to_string_lossy(),
                                bu_diag::file_error(&e)
                            ),
                            1,
                        );
                        failed = true;
                        continue;
                    }
                }
            };
            if headers {
                if !first {
                    writeln!(out)?
                }
                first = false;
                let label = if file == "-" {
                    "standard input".into()
                } else {
                    file.to_string_lossy()
                };
                writeln!(out, "==> {label} <==")?
            }
            if special && count == 0 {
                io::copy(&mut input, out)?;
                continue;
            }
            if bytes && !special {
                io::copy(&mut input.take(count as u64), out)?;
                continue;
            }
            let mut held = VecDeque::new();
            let mut records = 0usize;
            while special || records < count {
                let block = input.fill_buf()?;
                if block.is_empty() {
                    break;
                }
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
                input.consume(used)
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
        }
        Ok(())
    });
    diag.finish(result, failed.into())
}
use std::{
    collections::VecDeque,
    ffi::OsStr,
    fs::File,
    io::{self, BufRead, BufReader, Read, Write},
};
