#![forbid(unsafe_code)]
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

const HELP: &str = "Usage: sdiff [OPTION]... LEFT RIGHT
Display two files in parallel and optionally merge their changes.
  -w, --width N             Set the combined display width, normally 130 columns.
  -l, --left-column         Show matching text on the left only.
  -s, --suppress-common-linesHide unchanged lines.
  -o, --output FILE         Prompt for changes and write the result to FILE.
  -i, --ignore-case         Disregard differences in letter case.
  -b, --ignore-space-change Treat runs of whitespace alike.
  -W, --ignore-all-space    Ignore whitespace in comparisons.
  -Z, --ignore-trailing-spaceIgnore whitespace at line ends.
  -t, --expand-tabs         Display tabs as spaces.
      --tabsize N           Use tab stops every N columns.
  -B, --ignore-blank-lines  Ignore changes consisting of blank lines.
  -E, --ignore-tab-expansion Ignore changes in tab expansion.
  -I, --ignore-matching-lines RE Ignore changes where every line matches.
      --strip-trailing-cr   Drop a carriage return before a newline.
  -d, --minimal             Seek a shortest edit script.
  -H, --speed-large-files   Favor speed on large inputs.
  -a, --text                Compare binary data as lines.
  --help                    Show this summary.
  --version                 Print the release.
";

const OPTIONS: &[Spec] = &[
    Spec::new("width", Some('w'), Arg::Required),
    Spec::new("left-column", Some('l'), Arg::Flag),
    Spec::new("suppress-common-lines", Some('s'), Arg::Flag),
    Spec::new("output", Some('o'), Arg::Required),
    Spec::new("ignore-case", Some('i'), Arg::Flag),
    Spec::new("ignore-space-change", Some('b'), Arg::Flag),
    Spec::new("ignore-all-space", Some('W'), Arg::Flag),
    Spec::new("ignore-trailing-space", Some('Z'), Arg::Flag),
    Spec::new("expand-tabs", Some('t'), Arg::Flag),
    Spec::new("tabsize", None, Arg::Required),
    Spec::new("ignore-blank-lines", Some('B'), Arg::Flag),
    Spec::new("ignore-tab-expansion", Some('E'), Arg::Flag),
    Spec::new("ignore-matching-lines", Some('I'), Arg::Required),
    Spec::new("strip-trailing-cr", None, Arg::Flag),
    Spec::new("minimal", Some('d'), Arg::Flag),
    Spec::new("speed-large-files", Some('H'), Arg::Flag),
    Spec::new("text", Some('a'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", Some('v'), Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics("sdiff");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 2);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 2),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    match run(parsed) {
        Ok(status) => ExitCode::from(status),
        Err(e) => match e.get_ref().and_then(|e| e.downcast_ref::<Usage>()) {
            Some(Usage(reason)) => {
                let mut err = io::stderr().lock();
                let _ = err
                    .write_all(b"sdiff: ")
                    .and_then(|_| err.write_all(reason.as_encoded_bytes()))
                    .and_then(|_| {
                        err.write_all(b"\nsdiff: Try 'sdiff --help' for more information.\n")
                    });
                ExitCode::from(2)
            }
            None => diag.error(e, 2),
        },
    }
}

/// A usage error. The operand keeps its exact bytes.
#[derive(Debug)]
struct Usage(OsString);
impl std::fmt::Display for Usage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", bu_diag::option_value(&self.0))
    }
}
impl std::error::Error for Usage {}

use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{BufRead, Read},
    os::unix::fs::MetadataExt,
    process::Command,
};

fn edit(choice: &[u8], left: &[u8], right: &[u8]) -> io::Result<Vec<u8>> {
    let path = std::env::temp_dir().join(format!("sdiff.{}", std::process::id()));
    let (guard, mut f) = bu_sys::ScratchFile::create(path)?;
    if matches!(choice, b"l" | b"1" | b"b") {
        f.write_all(left)?
    }
    if matches!(choice, b"r" | b"2" | b"b") {
        f.write_all(right)?
    }
    if choice == b"d" {
        f.write_all(b"---\n")?;
        f.write_all(left)?;
        f.write_all(b"+++\n")?;
        f.write_all(right)?
    }
    drop(f);
    let editor = std::env::var_os("EDITOR").unwrap_or_else(|| "ed".into());
    if !Command::new(editor).arg(guard.path()).status()?.success() {
        return Err(io::Error::other("editor failed"));
    }
    fs::read(guard.path())
}

fn choose(
    out: &mut impl Write,
    dest: &mut File,
    hide: &mut bool,
    left: &[u8],
    right: &[u8],
) -> io::Result<bool> {
    loop {
        out.write_all(b"%")?;
        out.flush()?;
        let mut line = Vec::new();
        if bu_sys::stdin()?.read_until(b'\n', &mut line)? == 0 {
            return Ok(false);
        }
        let word = line.trim_ascii();
        match word {
            b"q" => return Ok(false),
            b"s" | b"v" => {
                *hide = word == b"s";
                continue;
            }
            b"l" | b"1" => dest.write_all(left)?,
            b"r" | b"2" => dest.write_all(right)?,
            [b'e', rest @ ..]
                if matches!(
                    rest.trim_ascii(),
                    b"" | b"l" | b"r" | b"1" | b"2" | b"b" | b"d"
                ) =>
            {
                dest.write_all(&edit(rest.trim_ascii(), left, right)?)?
            }
            _ => {
                writeln!(
                    out,
                    "l or r selects a side, e edits, s or v changes context, and q quits."
                )?;
                continue;
            }
        }
        return Ok(true);
    }
}

fn run(p: Parsed) -> io::Result<u8> {
    let mut patterns = Vec::new();
    let (mut expand, mut ignore_tabs, mut tab) = (false, false, 8);
    let mut opts = bu_diff::Options::default();
    let mut width = 130;
    let (mut left, mut hide, mut text) = (false, false, false);
    let mut dest = None;
    for o in p.options {
        match o.name {
            "width" => {
                width = o
                    .value
                    .and_then(OsStr::to_str)
                    .and_then(|s| s.parse().ok())
                    .filter(|&n| n > 0)
                    .ok_or_else(|| io::Error::other("invalid width"))?
            }
            "output" => dest = o.value,
            "left-column" => left = true,
            "suppress-common-lines" => hide = true,
            "ignore-case" => opts.ignore_case = true,
            "ignore-space-change" => opts.space = bu_diff::Space::Changes,
            "ignore-all-space" => opts.space = bu_diff::Space::All,
            "ignore-trailing-space" => opts.trim_end = true,
            "expand-tabs" => expand = true,
            "tabsize" => {
                tab = o
                    .value
                    .and_then(OsStr::to_str)
                    .and_then(|s| s.parse::<usize>().ok())
                    .filter(|n| (1..=1_000_000).contains(n))
                    .ok_or_else(|| io::Error::other("invalid tab size"))?
            }
            "ignore-tab-expansion" => ignore_tabs = true,
            "ignore-blank-lines" => opts.ignore_blank = true,
            "strip-trailing-cr" => opts.strip_trailing_cr = true,
            "ignore-matching-lines" => patterns.push(
                bu_regex::Regex::new_bytes(
                    o.value.unwrap().as_encoded_bytes(),
                    bu_regex::Options {
                        extended: false,
                        ..Default::default()
                    },
                )
                .map_err(|_| io::Error::other("invalid regular expression"))?,
            ),
            "minimal" => opts.minimal = true,
            "speed-large-files" => opts.speed_large_files = true,
            "text" => text = true,
            _ => unreachable!(),
        }
    }
    let usage = |reason: &str, operand: &OsStr| {
        let mut message = OsString::from(reason);
        message.push(" '");
        message.push(operand);
        message.push("'");
        io::Error::other(Usage(message))
    };
    let [a, b] = p.operands.as_slice() else {
        return Err(match p.operands.as_slice() {
            [] => usage("missing operand after", OsStr::new("sdiff")),
            [only] => usage("missing operand after", only),
            [_, _, extra, ..] => usage("extra operand", extra),
            _ => unreachable!(),
        });
    };
    let complain = |path: &OsStr, e: &io::Error| {
        let mut err = io::stderr().lock();
        let _ = err
            .write_all(b"diff: ")
            .and_then(|_| err.write_all(path.as_encoded_bytes()))
            .and_then(|_| writeln!(err, ": {}", bu_diag::file_error(e)));
    };
    // The reference's diff opens both files before reading either, and names
    // each one it cannot open, so a missing file leaves stdin unread. '-'
    // on both sides is one input compared with itself.
    let mut opened = Vec::new();
    for path in [a, b] {
        if *path == "-" {
            opened.push(None);
            continue;
        }
        match File::open(path) {
            Ok(file) => opened.push(Some(file)),
            Err(e) => complain(path, &e),
        }
    }
    if opened.len() < 2 {
        return Ok(2);
    }
    let mut data = [Vec::new(), Vec::new()];
    let mut stdin_read = false;
    for (i, (path, file)) in [a, b].into_iter().zip(opened).enumerate() {
        let result = match file {
            Some(mut file) => file.read_to_end(&mut data[i]).map(drop),
            None if stdin_read => {
                data[i] = data[0].clone();
                Ok(())
            }
            None => {
                stdin_read = true;
                bu_sys::stdin().and_then(|mut input| input.read_to_end(&mut data[i]).map(drop))
            }
        };
        if let Err(e) = result {
            complain(path, &e);
            return Ok(2);
        }
    }
    let [a_data, b_data] = data;
    let mut out = io::stdout().lock();
    if !text && (a_data.contains(&0) || b_data.contains(&0)) {
        if a_data == b_data {
            return Ok(0);
        }
        use std::os::unix::ffi::OsStrExt;
        out.write_all(b"Binary files ")?;
        out.write_all(a.as_bytes())?;
        out.write_all(b" and ")?;
        out.write_all(b.as_bytes())?;
        writeln!(out, " differ")?;
        return Ok(1);
    }
    let ignored = |line: &[u8]| {
        patterns
            .iter()
            .any(|re| re.is_match_bytes(line).unwrap_or(false))
    };
    opts.ignore = (!patterns.is_empty()).then_some(&ignored);
    opts.tab_width = (ignore_tabs && !opts.trim_end).then_some(tab);
    let diff = bu_diff::compare(&a_data, &b_data, &opts);
    let code = u8::from(diff.different());
    let Some(path) = dest else {
        out.write_all(&diff.display_columns(width, left, hide, tab, expand))?;
        return Ok(code);
    };
    if let Ok(target) = fs::metadata(path) {
        for src in [a, b] {
            if fs::metadata(src).is_ok_and(|m| (m.dev(), m.ino()) == (target.dev(), target.ino())) {
                return Err(io::Error::other("output is an input file"));
            }
        }
    }
    let mut dest = File::create(path)?;
    let (l, r) = (diff.lines(true), diff.lines(false));
    let mut prior = 0;
    for (x, y) in diff
        .edits()
        .chain(std::iter::once((l.len()..l.len(), r.len()..r.len())))
    {
        let same = l[prior..x.start].concat();
        dest.write_all(&same)?;
        if !hide {
            out.write_all(
                &bu_diff::compare(&same, &same, &opts)
                    .display_columns(width, left, false, tab, expand),
            )?
        }
        if x.is_empty() && y.is_empty() {
            break;
        }
        prior = x.end;
        let (lhs, rhs) = (l[x].concat(), r[y].concat());
        out.write_all(
            &bu_diff::compare(&lhs, &rhs, &opts).display_columns(width, false, false, tab, expand),
        )?;
        if !choose(&mut out, &mut dest, &mut hide, &lhs, &rhs)? {
            return Ok(2);
        }
    }
    Ok(code)
}
