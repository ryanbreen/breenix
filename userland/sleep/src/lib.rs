#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::process::ExitCode;

const HELP: &str = "Usage: sleep NUMBER[UNIT]...
Wait for the combined duration. Fractions are allowed.
Use s for seconds (default), m for minutes, h for hours or d for days.
      --help           Show usage
      --version        Show the release
";

const OPTIONS: &[Spec] = &[
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

fn seconds(word: &str) -> Option<f64> {
    let word = word.trim_start();
    let (value, suffix) = if let Some((number, used)) = bu_fmt::hex_prefix(word) {
        (number, &word[used..])
    } else {
        let split = word.strip_suffix(['s', 'm', 'h', 'd']).unwrap_or(word);
        (split.parse::<f64>().ok()?, &word[split.len()..])
    };
    let unit = match suffix {
        "" | "s" => 1.0,
        "m" => 60.0,
        "h" => 3600.0,
        "d" => 86400.0,
        _ => return None,
    };
    (value >= 0.0).then_some(value * unit)
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("sleep");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_long(OPTIONS, &args) {
        Ok(value) => value,
        Err(e) => return diag.usage(e, 1),
    };

    if let Some(option) = parsed.options.first() {
        match option.name {
            "help" => return diag.report_help(HELP, 0),
            "version" => return diag.report_version(env!("CARGO_PKG_VERSION"), 0),
            _ => unreachable!(),
        }
    }
    if parsed.operands.is_empty() {
        return diag.usage("missing operand", 1);
    }
    let mut total = 0.0;
    let mut invalid = false;
    for word in parsed.operands {
        if let Some(value) = word.to_str().and_then(seconds) {
            total += value;
        } else {
            invalid = true;
            diag.error(
                format!(
                    "invalid time interval {}",
                    String::from_utf8(bu_quote::Style::Locale.quote_bytes(word.as_encoded_bytes()))
                        .expect("locale quoting escapes invalid bytes")
                ),
                1,
            );
        }
    }
    if invalid {
        eprintln!("Try 'sleep --help' for more information.");
        return ExitCode::FAILURE;
    }
    // Bound each request to keep the nanosecond count representable even for infinity.
    const DAY: f64 = 86400.0;
    while total > DAY {
        std::thread::sleep(std::time::Duration::from_secs(86400));
        total -= DAY;
    }
    std::thread::sleep(std::time::Duration::from_secs_f64(total));
    ExitCode::SUCCESS
}
