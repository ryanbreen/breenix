use super::*;
use source::{parse, render, resolve};
use std::io::Read;

/// A diagnostic in the reference's words, kept as bytes so that names that
/// are not UTF-8 reach stderr unchanged. `prefix` puts the command's name
/// first; `usage` follows the message with the command's synopsis.
#[derive(Debug)]
struct Message {
    text: Vec<u8>,
    prefix: bool,
    usage: bool,
}
impl std::fmt::Display for Message {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.text.escape_ascii())
    }
}
impl std::error::Error for Message {}
fn message(parts: &[&[u8]], prefix: bool, usage: bool) -> io::Error {
    io::Error::other(Message {
        text: parts.concat(),
        prefix,
        usage,
    })
}
fn compiler_usage(name: &str) -> String {
    format!("{name} [-e names] [-o dir] [-R name] [-v[n]] [-V] [-w[n]] [-1aCDcfGgIKLNrsTtUx] source-file")
}
/// The one-line synopsis the reference prints after an option error.
fn synopsis(name: &str) -> String {
    match name {
        "toe" => "usage: toe [-ahsuUV] [-v n] [file...]".into(),
        "infocmp" => "Usage: infocmp [options] [-A directory] [-B directory] [termname...]".into(),
        _ => format!("Usage: {}", compiler_usage(name)),
    }
}

pub(super) struct Options {
    flags: Vec<u8>,
    pub width: usize,
    pub sort: u8,
    dirs: [Option<PathBuf>; 2],
    output: Option<PathBuf>,
    select: Vec<Vec<u8>>,
    files: Vec<OsString>,
}
impl Options {
    pub fn has(&self, f: u8) -> bool {
        self.flags.contains(&f)
    }
    fn read(name: &str, mut args: impl Iterator<Item = OsString>) -> io::Result<Self> {
        let mut o = Self {
            flags: match name {
                "captoinfo" => vec![b'I'],
                "infotocap" => vec![b'C'],
                _ => vec![],
            },
            width: 60,
            sort: b'i',
            dirs: [None, None],
            output: None,
            select: vec![],
            files: vec![],
        };
        while let Some(a) = args.next() {
            if a == "--" {
                o.files.extend(args);
                break;
            }
            if a == "--help" {
                o.flags.push(b'?');
                continue;
            }
            if a == "--version" {
                o.flags.push(b'V');
                continue;
            }
            if a == "-" || !a.as_bytes().starts_with(b"-") {
                o.files.push(a);
                continue;
            }
            let mut rest = &a.as_bytes()[1..];
            while let Some((&f, r)) = rest.split_first() {
                rest = r;
                let required = match name {
                    "infocmp" => b"ABsw".as_slice(),
                    "toe" => b"uU",
                    _ => b"eo",
                };
                let allowed = match name {
                    "infocmp" => b"01cCdDILnqVx".as_slice(),
                    "toe" => b"ahsV",
                    _ => b"01cCDIKLNqrsTUVx",
                };
                if required.contains(&f) || matches!(f, b'w' | b'Q') {
                    let v = if !rest.is_empty() {
                        let s = OsStr::from_bytes(rest).to_owned();
                        rest = &[];
                        s
                    } else if !required.contains(&f) {
                        continue;
                    } else {
                        args.next().ok_or_else(|| {
                            message(
                                &[b"option requires an argument -- '", &[f], b"'"],
                                true,
                                true,
                            )
                        })?
                    };
                    match f {
                        b'A' | b'B' => o.dirs[(f - b'A') as usize] = Some(v.into()),
                        b'o' => o.output = Some(v.into()),
                        b'e' => {
                            o.select = v
                                .as_bytes()
                                .split(|&c| c == b',')
                                .map(<[u8]>::to_vec)
                                .collect()
                        }
                        b'w' => {
                            o.width = v.to_str().and_then(|s| s.parse().ok()).ok_or_else(|| {
                                message(
                                    &[b"Expected a number, not \"", v.as_bytes(), b"\""],
                                    false,
                                    false,
                                )
                            })?
                        }
                        b's' => o.sort = *v.as_bytes().first().ok_or_else(bad)?,
                        b'u' | b'U' => o.files.push(v),
                        _ => (),
                    }
                } else if !allowed.contains(&f) {
                    return Err(message(&[b"invalid option -- '", &[f], b"'"], true, true));
                }
                if b"CILK".contains(&f) {
                    o.flags.retain(|x| !b"CILK".contains(x));
                }
                o.flags.push(f);
            }
        }
        Ok(o)
    }
}
fn path(out: &mut dyn Write, p: &Path) -> io::Result<()> {
    out.write_all(p.as_os_str().as_bytes())
}
fn load(p: &OsStr) -> io::Result<Vec<u8>> {
    if p != "-" {
        return fs::read(p);
    }
    let mut data = vec![];
    io::stdin().read_to_end(&mut data)?;
    Ok(data)
}
fn toe(o: &Options, out: &mut dyn Write) -> io::Result<()> {
    if o.has(b'u') || o.has(b'U') {
        let mut graph = BTreeMap::<Vec<u8>, Vec<Vec<u8>>>::new();
        let source = o.files.first().ok_or_else(bad)?;
        let data =
            load(source).map_err(|_| message(&[b"can't open ", source.as_bytes()], true, false))?;
        for e in parse(&data, o)? {
            for parent in &e.uses {
                let (key, val) = if o.has(b'u') {
                    (e.id(), parent.as_slice())
                } else {
                    (parent.as_slice(), e.id())
                };
                graph.entry(key.to_vec()).or_default().push(val.to_vec());
            }
        }
        for (key, values) in graph {
            out.write_all(&key)?;
            out.write_all(b": ")?;
            out.write_all(&values.join(&b' '))?;
            writeln!(out)?;
        }
        return Ok(());
    }
    let dirs = if o.files.is_empty() {
        roots()
    } else {
        o.files.iter().map(PathBuf::from).collect()
    };
    for dir in dirs {
        if !dir.is_dir() && o.files.is_empty() {
            continue;
        }
        // A directory that cannot be read is skipped without an error, as
        // the reference does in the suite's absent-dir case.
        let Ok(subs) = fs::read_dir(&dir) else {
            continue;
        };
        let mut rows = BTreeMap::new();
        for sub in subs {
            let sub = sub?;
            if !sub.file_type()?.is_dir() {
                continue;
            }
            for item in fs::read_dir(sub.path())? {
                let item = item?;
                if !item.file_type()?.is_file() {
                    continue;
                }
                if let Ok(e) = Entry::decode(&fs::read(item.path())?) {
                    if item.file_name().as_bytes() == e.id() {
                        rows.insert(e.id().to_vec(), e.names);
                    }
                }
            }
        }
        if o.has(b'h') {
            out.write_all(b"#\n#")?;
            path(out, &dir)?;
            out.write_all(b":\n#\n")?;
        }
        for (id, names) in &rows {
            out.write_all(id)?;
            out.write_all(&b"          "[id.len().min(10)..])?;
            out.write_all(b"\t")?;
            out.write_all(names.rsplit(|&c| c == b'|').next().unwrap())?;
            writeln!(out)?;
        }
        if !o.has(b'a') && o.files.is_empty() && !rows.is_empty() {
            break;
        }
    }
    Ok(())
}
fn describe(o: &Options, out: &mut dyn Write) -> io::Result<()> {
    let mut files = o.files.clone();
    if files.is_empty() {
        files.push(
            env::var_os("TERM")
                .ok_or_else(|| message(&[b"environment variable TERM not set"], true, false))?,
        )
    }
    let entries = files
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let d = o.dirs[i.min(1)].as_deref();
            lookup(n.as_bytes(), d)
                .or_else(|e| {
                    if d.is_none() && e.kind() == io::ErrorKind::NotFound {
                        Entry::load(n).map(|x| (x, PathBuf::from("built-in")))
                    } else {
                        Err(e)
                    }
                })
                .map_err(|e| {
                    if e.kind() == io::ErrorKind::NotFound {
                        message(
                            &[
                                b"error: no match in terminfo database for terminal type \"",
                                n.as_bytes(),
                                b"\"",
                            ],
                            true,
                            false,
                        )
                    } else {
                        e
                    }
                })
        })
        .collect::<io::Result<Vec<_>>>()?;
    let (e, from) = &entries[0];
    if entries.len() == 1 {
        if !o.has(b'q') {
            out.write_all(b"#\tReconstructed via infocmp from file: ")?;
            path(out, from)?;
            writeln!(out)?;
        }
        return render(e, o, out);
    }
    for (other, _) in &entries[1..] {
        if !o.has(b'q') {
            out.write_all(b"comparing ")?;
            out.write_all(e.id())?;
            out.write_all(b" to ")?;
            out.write_all(other.id())?;
            writeln!(out, ".")?;
        }
        for (kind, title) in ["booleans", "numbers", "strings"].iter().enumerate() {
            if !o.has(b'q') {
                writeln!(out, "    comparing {title}.")?;
            }
            let mut keys: Vec<_> = catalog()
                .iter()
                .filter(|k| k.kind == kind && (o.has(b'x') || !k.short.starts_with(b"OT")))
                .map(|k| k.short)
                .collect();
            if o.has(b'x') {
                keys.extend(
                    e.caps
                        .iter()
                        .chain(&other.caps)
                        .filter(|(_, v)| v.kind() == kind)
                        .map(|(k, _)| k.as_slice()),
                );
            }
            keys.sort();
            keys.dedup();
            for k in keys {
                let (a, b) = (e.caps.get(k), other.caps.get(k));
                if if o.has(b'c') {
                    a.is_some() && a == b
                } else if o.has(b'n') {
                    a.is_none() && b.is_none()
                } else {
                    a != b
                } {
                    out.write_all(b"\t")?;
                    out.write_all(k)?;
                    for (sep, v) in [(": ", a), (if kind == 0 { ":" } else { ", " }, b)] {
                        write!(out, "{sep}")?;
                        match v {
                            Some(Value::Flag) => write!(out, "T")?,
                            Some(Value::Number(n)) => write!(out, "{n}")?,
                            Some(Value::Text(t)) => {
                                out.write_all(b"'")?;
                                out.write_all(&source::escape(t, false))?;
                                out.write_all(b"'")?
                            }
                            None => out.write_all([b"F".as_slice(), b"NULL", b"NULL"][kind])?,
                        }
                    }
                    writeln!(out, ".")?;
                }
            }
        }
    }
    Ok(())
}
fn install(root: &Path, e: &Entry) -> io::Result<()> {
    let data = e.encode()?;
    for alias in e.aliases() {
        safe(alias)?;
        let dir = root.join(OsStr::from_bytes(&alias[..1]));
        fs::create_dir_all(&dir)?;
        if fs::symlink_metadata(&dir)?.file_type().is_symlink() {
            return Err(bad());
        }
        let tmp = dir.join(format!(".tic-{}", std::process::id()));
        let mut file = fs::File::create_new(&tmp)?;
        if let Err(err) = file
            .write_all(&data)
            .and_then(|()| fs::rename(&tmp, dir.join(OsStr::from_bytes(alias))))
        {
            let _ = fs::remove_file(tmp);
            return Err(err);
        }
    }
    Ok(())
}
fn run(name: &str, version: &str, o: Options, out: &mut dyn Write) -> io::Result<()> {
    if o.has(b'?') {
        let usage = match name {
            "toe" => "[-ahs] [directory ...] or toe -u|-U source",
            "infocmp" => "[-1CIx] [-A dir] [-B dir] [term ...]",
            _ => "[-1cCIx] [-e names] [-o directory] source",
        };
        let purpose = match name {
            "toe" => "List terminal names or show dependencies in either direction.",
            "infocmp" => "Display a description or compare terminal capabilities.",
            _ => "Check, translate, or compile terminal descriptions.",
        };
        return writeln!(out, "Usage: {name} {usage}\n{purpose}");
    }
    if o.has(b'V') {
        return writeln!(out, "{}", bu_diag::version_line(name, version));
    }
    if o.has(b'D') {
        for p in roots() {
            path(out, &p)?;
            writeln!(out)?;
        }
        return Ok(());
    }
    if name == "toe" {
        return toe(&o, out);
    }
    if name == "infocmp" {
        return describe(&o, out);
    }
    if o.files.len() > 1 {
        return Err(io::Error::other(format!(
            "Too many file names.  Usage:\n\t{}",
            compiler_usage(name)
        )));
    }
    let data = if let Some(f) = o.files.first() {
        load(f).map_err(|e| {
            if name == "tic" {
                let reason = bu_diag::file_error(&e);
                message(
                    &[b"cannot open '", f.as_bytes(), b"': ", reason.as_bytes()],
                    true,
                    false,
                )
            } else {
                e
            }
        })?
    } else if name == "captoinfo" {
        load(&env::var_os("TERMCAP").unwrap_or_else(|| "/etc/termcap".into()))?
    } else if name == "tic" {
        return Err(io::Error::other(format!(
            "File name needed.  Usage:\n\t{}",
            compiler_usage(name)
        )));
    } else {
        return Err(bad());
    };
    let all = parse(&data, &o)?;
    let root = o
        .output
        .clone()
        .or_else(|| env::var_os("TERMINFO").map(PathBuf::from))
        .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".terminfo")));
    let mut count = 0;
    for e in &all {
        if !o.select.is_empty() && !e.aliases().any(|a| o.select.iter().any(|s| s == a)) {
            continue;
        }
        let display = o.flags.iter().any(|f| b"ICLK".contains(f));
        let resolved;
        let item = if !display || o.has(b'r') || o.has(b'c') {
            resolved = resolve(e, &all, &mut vec![])?;
            &resolved
        } else {
            e
        };
        if o.has(b'c') {
            item.encode()?;
            continue;
        }
        if display {
            render(item, &o, out)?
        } else {
            install(root.as_deref().ok_or_else(bad)?, item)?
        }
        count += 1
    }
    if o.has(b's') {
        eprintln!("{count} entries processed.")
    }
    Ok(())
}
/// Run tic, toe, infocmp, captoinfo or infotocap; `version` is the command's own.
pub fn command(name: &str, version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let mut out = io::stdout().lock();
    match bu_sys::default_sigpipe()
        .and_then(|_| Options::read(name, argv.skip(1)))
        .and_then(|o| run(name, version, o, &mut out))
        .and_then(|_| out.flush())
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let mut err = io::stderr().lock();
            let _ = match e.get_ref().and_then(|r| r.downcast_ref::<Message>()) {
                Some(m) => {
                    let mut text = if m.prefix {
                        format!("{name}: ").into_bytes()
                    } else {
                        vec![]
                    };
                    text.extend_from_slice(&m.text);
                    text.push(b'\n');
                    if m.usage {
                        text.extend_from_slice(synopsis(name).as_bytes());
                        text.push(b'\n');
                    }
                    err.write_all(&text)
                }
                None => writeln!(err, "{name}: {e}"),
            };
            ExitCode::FAILURE
        }
    }
}

#[test]
fn listing_order() {
    let o = Options::read("infocmp", ["-1x".into()].into_iter()).unwrap();
    let e = parse(b"term, AX, am, OTbs, cub1=X, cub=Y, AZ=Z,", &o).unwrap();
    let mut out = vec![];
    render(&e[0], &o, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "term,\n\tOTbs,\n\tam,\n\tAX,\n\tcub=Y,\n\tcub1=X,\n\tAZ=Z,\n"
    );
}

#[test]
fn export_padding() {
    let o = Options::read("infotocap", ["-1".into()].into_iter()).unwrap();
    let e = parse(br"term, el=\E[K$<3>, sgr=%?%p1%tX%;,", &o).unwrap();
    let mut out = vec![];
    render(&e[0], &o, &mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(
        text.contains(r":ce=3\E[K:") && text.contains(":..sa=%?%p1%tX%;:"),
        "{text}"
    );
}

#[test]
fn import_keys() {
    let o = Options::read("captoinfo", std::iter::empty()).unwrap();
    let e = parse(br"term:@7=\EOF:#2=\E[1;2H:cl=50\E[H\E[J:", &o).unwrap();
    assert_eq!(e[0].text("kend"), Some(&b"\x1bOF"[..]));
    assert_eq!(e[0].text("kHOM"), Some(&b"\x1b[1;2H"[..]));
    assert_eq!(e[0].text("clear"), Some(&b"\x1b[H\x1b[J$<50/>"[..]));
}
