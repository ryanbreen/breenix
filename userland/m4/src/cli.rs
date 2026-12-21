use super::*;
use bu_opt::{
    Arg::{Flag, Optional, Required},
    Spec,
};
use std::ffi::OsString;
use std::process::ExitCode;

const OPTIONS: &[Spec] = &[
    Spec::new("help", None, Flag),
    Spec::new("version", None, Flag),
    Spec::new("fatal-warnings", Some('E'), Flag),
    Spec::new("interactive", Some('i'), Flag),
    Spec::short_only("interactive-old", 'e'),
    Spec::new("prefix-builtins", Some('P'), Flag),
    Spec::new("quiet", Some('Q'), Flag),
    Spec::new("silent", None, Flag),
    Spec::new("warn-macro-sequence", None, Optional),
    Spec::new("word-regexp", Some('W'), Required),
    Spec::new("define", Some('D'), Required),
    Spec::new("undefine", Some('U'), Required),
    Spec::new("include", Some('I'), Required),
    Spec::new("synclines", Some('s'), Flag),
    Spec::new("gnu", Some('g'), Flag),
    Spec::new("traditional", Some('G'), Flag),
    Spec::new("hashsize", Some('H'), Required),
    Spec::new("nesting-limit", Some('L'), Required),
    Spec::new("diversions", Some('N'), Required),
    Spec::new("", Some('B'), Required),
    Spec::new("", Some('S'), Required),
    Spec::new("", Some('T'), Required),
    Spec::new("freeze-state", Some('F'), Required),
    Spec::new("reload-state", Some('R'), Required),
    Spec::new("debug", Some('d'), Optional),
    Spec::new("debugfile", None, Optional),
    Spec::new("arglength", Some('l'), Required),
    Spec::new("error-output", Some('o'), Required),
    Spec::new("trace", Some('t'), Required),
];
const HELP: &str = "Usage: m4 [OPTION]... [FILE]...
Expand macros in each FILE or read standard input with -.
  -D NAME[=BODY]    Install a macro before reading the next input
  -U NAME           Remove a definition
  -I DIR            Search this directory for input files
  -P                Put builtins in the m4_ namespace
  -Q, -E            Silence warnings or make them affect exit status
  -g, -G            Enable GNU extensions or select traditional builtins
  -L N              Limit nesting to N macro calls
  -s                Emit line directives
  -t NAME           Trace calls to NAME
  -d[FLAGS]         Add arguments (a), results (e), or quotes (q) to traces
  --help, --version Show command information
";

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args = argv.skip(1).collect::<Vec<_>>();
    match run(&args) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            let _ = writeln!(io::stderr(), "m4: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(mut args: &[OsString]) -> Result<u8> {
    // Read through the next operand only. Preserve the position of options
    // that change the macro environment between input files.
    let mut actions = Vec::new();
    let (mut prefix, mut traditional, mut files) = (false, false, false);
    while !args.is_empty() {
        let parsed = match bu_opt::parse_native(OPTIONS, args, true, |_| false) {
            Ok(v) => v,
            Err(msg) => {
                io::stderr().write_all(
                    &[
                        b"m4: ",
                        msg.as_bytes(),
                        b"\nTry `m4 --help' for more information.\n",
                    ]
                    .concat(),
                )?;
                return Ok(1);
            }
        };
        let consumed = args.len() - parsed.operands.len();
        let end = consumed != 0
            && args[consumed - 1] == "--"
            && !parsed.options.last().is_some_and(|o| {
                o.value
                    .is_some_and(|v| std::ptr::eq(v, args[consumed - 1].as_os_str()))
            });
        for opt in parsed.options {
            match opt.name {
                "help" => {
                    io::stdout().write_all(HELP.as_bytes())?;
                    return Ok(0);
                }
                "version" => {
                    writeln!(
                        io::stdout(),
                        "m4 (Wonderland) {}",
                        env!("CARGO_PKG_VERSION")
                    )?;
                    return Ok(0);
                }
                "prefix-builtins" => prefix = true,
                "gnu" => traditional = false,
                "traditional" => traditional = true,
                "word-regexp" | "interactive" | "interactive-old" => {
                    return Err(io::Error::other(format!(
                        "unsupported option --{}",
                        opt.name
                    )))
                }
                _ => actions.push((opt.name, opt.value.map(OsStr::as_bytes))),
            }
        }
        args = &args[consumed..];
        if args.is_empty() {
            break;
        }
        files = true;
        let count = if end { args.len() } else { 1 };
        for path in &args[..count] {
            actions.push(("file", Some(path.as_bytes())))
        }
        args = &args[count..];
    }
    if !files {
        actions.push(("file", Some(b"-")))
    }
    let mut m = Processor::new(io::BufWriter::new(io::stdout().lock()), prefix, traditional);
    let (mut frozen, mut reload) = (None, None);
    for &(name, value) in &actions {
        let val = value.unwrap_or_default();
        let num = || {
            std::str::from_utf8(val)
                .ok()
                .and_then(|s| s.parse::<usize>().ok())
                .ok_or_else(|| io::Error::other(format!("invalid number for --{name}")))
        };
        match name {
            "freeze-state" => frozen = Some(val),
            "reload-state" => reload = Some(val),
            "warn-macro-sequence" => {
                let pat = value.unwrap_or(br"\$\({[^}]*}\|[0-9][0-9]+\)");
                m.sequence = if pat.is_empty() {
                    None
                } else {
                    Some(
                        bu_regex::Regex::new_bytes(
                            &bu_regex::emacs(pat),
                            bu_regex::Options {
                                extended: false,
                                ..bu_regex::Options::default()
                            },
                        )
                        .map_err(io::Error::other)?,
                    )
                };
            }
            "quiet" | "silent" => m.quiet = true,
            "fatal-warnings" => m.fatal = m.fatal.saturating_add(1),
            "include" => m.dirs.push(OsStr::from_bytes(val).into()),
            "nesting-limit" => {
                m.limit = num()?;
                if m.limit == 0 {
                    m.limit = usize::MAX
                }
            }
            "arglength" => m.arglen = num()?,
            "debug" => {
                m.flags = value.unwrap_or(b"aeq").to_vec();
                m.trace_all = m.flags.contains(&b't')
            }
            "error-output" => m.set_debug(val)?,
            "hashsize" => {
                m.defs.try_reserve(num()?).map_err(io::Error::other)?;
            }
            "" | "diversions" => {
                num()?;
                m.warn(b"obsolete option ignored")?;
            }
            _ => (),
        }
    }
    if !traditional {
        if let Some(paths) = std::env::var_os("M4PATH") {
            m.dirs.extend(std::env::split_paths(&paths))
        }
    }
    if let Some(name) = reload {
        let (_, data) = m.file(name)?;
        if let Err(err) = m.load(&data) {
            if err.kind() == io::ErrorKind::Unsupported {
                m.diagnostic(err.to_string().as_bytes())?;
                return Ok(63);
            }
            return Err(err);
        }
    }
    for (name, value) in actions {
        if m.exit {
            break;
        }
        let val = value.unwrap_or_default();
        match name {
            "define" => {
                let mut parts = val.splitn(2, |&b| b == b'=');
                m.define(
                    parts.next().unwrap(),
                    Definition::Text(parts.next().unwrap_or_default().to_vec()),
                    false,
                )
            }
            "undefine" => {
                m.defs.remove(val);
            }
            "trace" => {
                m.trace.insert(val.to_vec());
            }
            "debugfile" if value == Some(b"") => m.debug = Box::new(io::sink()),
            "debugfile" => m.set_debug(val)?,
            "synclines" => m.sync = true,
            "file" => {
                let (path, text) = if val == b"-" {
                    (b"stdin".to_vec(), {
                        use std::io::Read;
                        let mut input = Vec::new();
                        io::stdin().lock().read_to_end(&mut input)?;
                        input
                    })
                } else {
                    match m.file(val) {
                        Ok(data) => data,
                        Err(e) => {
                            m.file_error(val, e)?;
                            continue;
                        }
                    }
                };
                if let Err(err) = m.process(&path, &text) {
                    m.diagnostic(err.to_string().as_bytes())?;
                    m.exit = true;
                }
            }
            _ => (),
        }
    }
    while !m.exit && !m.wrap.is_empty() {
        let text = std::mem::take(&mut m.wrap)
            .into_iter()
            .rev()
            .flatten()
            .collect::<Vec<_>>();
        m.process(b"stdin", &text)?;
    }
    if let Some(path) = frozen {
        let mut file = io::BufWriter::new(std::fs::File::create(OsStr::from_bytes(path))?);
        m.freeze(&mut file)?;
        file.flush()?;
    } else {
        m.dest = 0;
        m.drain()?;
    }
    m.out.flush()?;
    Ok(m.status)
}
