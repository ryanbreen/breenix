#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::process::ExitCode;
const HELP: &str = "Usage: truncate [OPTION]... FILE...
Resize files, filling any new space with zero bytes.
  -s --size=SIZE  Use bytes or a scaled count. + and - adjust, < and > bound,
                  / rounds down and % rounds up to a multiple.
  -r --reference=FILE  Start at FILE's length
  -o --io-blocks  Count filesystem blocks   -c --no-create  Skip missing files
  --help  Show usage
  --version  Show the release
";
const OPTIONS: &[Spec] = &[
    Spec::new("no-create", Some('c'), Arg::Flag),
    Spec::new("io-blocks", Some('o'), Arg::Flag),
    Spec::new("reference", Some('r'), Arg::Required),
    Spec::new("size", Some('s'), Arg::Required),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let name = "truncate";
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();

    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for opt in &parsed.options {
        match opt.name {
            "help" => return diag.report_help(HELP, 0),
            "version" => return diag.report_version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    let files = parsed.operands;

    use std::{
        fs::{self, OpenOptions},
        io,
        os::unix::fs::MetadataExt,
    };
    let mut create = true;
    let mut blocks = false;
    let mut reference = None;
    let mut size = None;
    for o in parsed.options {
        match o.name {
            "no-create" => create = false,
            "io-blocks" => blocks = true,
            "reference" => reference = o.value,
            "size" => size = o.value,
            _ => {}
        }
    }
    if reference.is_none() && size.is_none() {
        return diag.usage("you must specify either ‘--size’ or ‘--reference’", 1);
    }
    if blocks && size.is_none() {
        return diag.usage("you must specify ‘--size’ with ‘--io-blocks’", 1);
    }
    let mut op = '=';
    let mut count = 0;
    if let Some(s) = size {
        let Some(text) = s.to_str() else {
            return diag.error(format!("Invalid number: {}", bu_quote::locale(s)), 1);
        };
        let mut digits = text.trim_start();
        if digits.starts_with(['+', '-', '<', '>', '/', '%']) {
            op = digits.as_bytes()[0] as char;
            digits = &digits[1..]
        }
        count = match digits.parse::<u64>().ok().or_else(|| {
            let suffix = digits.trim_start_matches('0');
            let zero =
                suffix.len() < digits.len() && !suffix.starts_with(|c: char| c.is_ascii_digit());
            match bu_fmt::BlockSize::parse(if zero { suffix } else { digits }) {
                Some(bu_fmt::BlockSize::Fixed(..)) if zero => Some(0),
                Some(bu_fmt::BlockSize::Fixed(n, _)) => n.get().try_into().ok(),
                _ => None,
            }
        }) {
            Some(n) => n,
            None => return diag.error(format!("Invalid number: {}", bu_quote::locale(s)), 1),
        };
        if count == 0 && matches!(op, '/' | '%') {
            return diag.error("division by zero", 1);
        }
        if reference.is_some() && op == '=' {
            return diag.usage("you must specify a relative ‘--size’ with ‘--reference’", 1);
        }
    }
    if files.is_empty() {
        return diag.usage("missing file operand", 1);
    }
    let base = match reference.map(fs::metadata).transpose() {
        Ok(m) => m.map(|v| v.len()),
        Err(e) => {
            return diag.error(
                format!(
                    "cannot stat {}: {}",
                    bu_quote::diagnostic(reference.unwrap()),
                    bu_diag::file_error(&e)
                ),
                1,
            )
        }
    };
    let mut status = ExitCode::SUCCESS;
    for path in files {
        let f = match OpenOptions::new()
            .write(true)
            .create(create)
            .truncate(false)
            .open(path)
        {
            Err(e) if !create && e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => {
                status = diag.error(
                    format!(
                        "cannot open {} for writing: {}",
                        bu_quote::diagnostic(path),
                        bu_diag::file_error(&e)
                    ),
                    1,
                );
                continue;
            }
            Ok(f) => f,
        };
        let result = f.metadata().and_then(|m| {
            let start = base.unwrap_or(m.len());
            let n = u128::from(count) * u128::from(if blocks { m.blksize() } else { 1 });
            let start = u128::from(start);
            let target = match op {
                '+' => start + n,
                '-' => start.saturating_sub(n),
                '<' => start.min(n),
                '>' => start.max(n),
                '/' | '%' if n == 0 => return Err(io::ErrorKind::InvalidInput.into()),
                '/' => start / n * n,
                '%' => start.div_ceil(n) * n,
                _ if size.is_none() => start,
                _ => n,
            };
            if target > i64::MAX as u128 {
                return Err(io::Error::from_raw_os_error(27));
            }
            f.set_len(target as u64)
        });
        if let Err(e) = result {
            status = diag.error(
                format!(
                    "failed to truncate {}: {}",
                    bu_quote::diagnostic(path),
                    bu_diag::file_error(&e)
                ),
                1,
            )
        }
    }
    status
}
