//! Info-ZIP command interfaces. Paths and comments stay in their original bytes.
use super::*;
use std::{
    fs,
    io::{BufRead, BufReader},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};
mod inspect;
mod record;
use record::{Archive, Create, Input, Item};
#[cfg(test)]
mod tests;

/// The diagnostic is already written in the reference's form; exit with this status.
#[derive(Debug)]
struct Exit(u8);
impl std::fmt::Display for Exit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "exit status {}", self.0)
    }
}
impl std::error::Error for Exit {}

/// Write `lines` to `out` and end the command with `status`.
fn fail(mut out: impl Write, lines: &[&[u8]], status: u8) -> io::Error {
    let text = lines.concat();
    if let Err(e) = out.write_all(&text).and_then(|()| out.flush()) {
        return e;
    }
    io::Error::other(Exit(status))
}

fn zone() -> Zone {
    Zone::load(std::env::var("TZ").ok().as_deref()).unwrap_or_else(|_| Zone::utc())
}
fn matches(patterns: &[Vec<u8>], name: &[u8]) -> bool {
    patterns
        .iter()
        .any(|p| bu_walk::matches_bytes(p, name, false))
}

#[derive(Default)]
struct Args {
    flags: Vec<u8>,
    paths: Vec<Vec<u8>>,
    include: Vec<Vec<u8>>,
    exclude: Vec<Vec<u8>>,
    dir: PathBuf,
    level: u8,
    limit: u64,
    /// -@: read the names to add from stdin.
    names_stdin: bool,
}
impl Args {
    fn has(&self, b: u8) -> bool {
        self.flags.contains(&b)
    }
    fn selected(&self, name: &[u8]) -> bool {
        (self.include.is_empty() || matches(&self.include, name)) && !matches(&self.exclude, name)
    }
    fn parse(cmd: &str, args: impl Iterator<Item = Vec<u8>>) -> Result<Self> {
        let mut args = args.peekable();
        let mut a = Args {
            level: 6,
            limit: 36_000,
            ..Default::default()
        };
        let mut options = true;
        while let Some(v) = args.next() {
            if options && v == b"--" {
                options = false;
                continue;
            }
            if !options || v.len() < 2 || v[0] != b'-' {
                a.paths.push(v);
                continue;
            }
            let flags: &[u8] = match v.as_slice() {
                b"--recurse-paths" => b"r",
                b"--junk-paths" => b"j",
                b"--quiet" => b"q",
                b"--delete" => b"d",
                b"--update" => b"u",
                b"--freshen" => b"f",
                b"--symlinks" => b"y",
                b"--exclude" => b"x",
                b"--include" => b"i",
                b"--names-stdin" => b"@",
                b"--no-dir-entries" => b"D",
                b"--no-extra" => b"X",
                b"--archive-comment" => b"z",
                _ => &v[1..],
            };
            for (i, &flag) in flags.iter().enumerate() {
                let rest = &flags[i + 1..];
                match (cmd, flag) {
                    ("zip", b'0'..=b'9') => a.level = flag - b'0',
                    ("zip" | "zipinfo", b'x') | ("zip", b'i') => {
                        let list = if flag == b'x' {
                            &mut a.exclude
                        } else {
                            &mut a.include
                        };
                        if !rest.is_empty() {
                            list.push(rest.to_vec())
                        } else {
                            while let Some(p) = args.next_if(|p| p.len() < 2 || p[0] != b'-') {
                                if p == b"@" {
                                    break;
                                }
                                list.push(p)
                            }
                        }
                        break;
                    }
                    ("zipsplit", b'n' | b'b') | ("zipnote", b'b') => {
                        let val = if !rest.is_empty() {
                            rest.to_vec()
                        } else {
                            args.next().ok_or_else(|| bad("missing value"))?
                        };
                        if flag == b'b' {
                            a.dir = path(&val).to_owned()
                        } else {
                            a.limit = std::str::from_utf8(&val)
                                .ok()
                                .and_then(|s| s.parse().ok())
                                .ok_or_else(|| bad("invalid size"))?
                        }
                        break;
                    }
                    ("zip", b'@') => a.names_stdin = true,
                    (
                        "zip",
                        b'r' | b'j' | b'q' | b'd' | b'u' | b'f' | b'y' | b'D' | b'X' | b'z' | b'g',
                    )
                    | (
                        "zipinfo",
                        b'1' | b'2' | b'h' | b't' | b's' | b'm' | b'l' | b'T' | b'z' | b'C',
                    )
                    | ("zipnote", b'w')
                    | ("zipsplit", b't' | b's' | b'q') => a.flags.push(flag),
                    _ => return Err(bad("invalid command arguments")),
                }
            }
        }
        Ok(a)
    }
}

fn extract_first(mut reader: impl Read) -> Result<()> {
    // A pipe can deliver the signature in pieces; read up to four bytes first.
    let mut head = Vec::with_capacity(4);
    reader.by_ref().take(4).read_to_end(&mut head)?;
    let gzip = head.starts_with(&[31, 139]);
    if !gzip && head != b"PK\x03\x04" {
        return Err(fail(
            io::stderr(),
            &[b"funzip error: input not a zip or gzip file\n"],
            3,
        ));
    }
    let mut r = BufReader::new(io::Cursor::new(head).chain(reader));
    let mut w = io::stdout().lock();
    let mut work = bu_flate::Work::default();
    if gzip {
        bu_flate::decode_member(&mut r, &mut w, &mut work)?;
    } else {
        bu_flate::first_member(&mut r, &mut w, &mut work)?;
        let mut next = [0; 4];
        if r.read_exact(&mut next).is_ok() && next == *b"PK\x03\x04" {
            eprintln!("funzip warning: zipfile has more than one entry--rest ignored")
        }
    }
    w.flush()
}

impl Archive {
    fn add(&mut self, a: &Args, p: &Path, seen: &mut BTreeSet<(u64, u64)>) -> Result<()> {
        let meta = if p == Path::new("-") {
            None
        } else {
            let result = if a.has(b'y') {
                fs::symlink_metadata(p)
            } else {
                fs::metadata(p)
            };
            match result {
                Ok(m) => Some(m),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    if !a.has(b'q') {
                        let mut out: Box<dyn Write> = if a.paths[0] == b"-" {
                            Box::new(io::stderr())
                        } else {
                            Box::new(io::stdout())
                        };
                        out.write_all(b"\tzip warning: name not matched: ")?;
                        line(&mut out, p.as_os_str().as_bytes())?;
                    }
                    return Ok(());
                }
                Err(e) => return Err(e),
            }
        };
        let mut name = p.as_os_str().as_bytes().to_vec();
        while name.starts_with(b"./") || name.starts_with(b"/") {
            name.drain(..if name[0] == b'/' { 1 } else { 2 });
        }
        let dir = meta.as_ref().is_some_and(|m| m.is_dir());
        if let Some(m) = &meta {
            if self
                .source
                .as_ref()
                .and_then(|f| f.metadata().ok())
                .is_some_and(|s| s.dev() == m.dev() && s.ino() == m.ino())
            {
                return Ok(());
            }
            if !dir && !m.is_file() && !m.is_symlink() {
                return Err(bad("unsupported file type"));
            }
            if dir && !seen.insert((m.dev(), m.ino())) {
                return Ok(());
            }
        }
        if a.has(b'j') {
            name = p
                .file_name()
                .map(|s| s.as_bytes().to_vec())
                .unwrap_or_default()
        }
        if dir && !name.ends_with(b"/") {
            name.push(b'/')
        }
        let skip = dir && (a.has(b'D') || a.has(b'j') || name == b"./" || name == b"/");
        if !skip && a.selected(&name) {
            let index = self.items.iter().position(|i| i.entry.name == name);
            if a.has(b'j') && index.is_some_and(|i| self.items[i].is_new()) {
                return Err(bad("duplicate name after removing paths"));
            }
            let time = meta.as_ref().map_or(0, MetadataExt::mtime);
            let update = if let Some(i) = index {
                let e = &self.items[i].entry;
                !(a.has(b'f') || a.has(b'u'))
                    || e.timestamp(&zone()).is_none_or(|t| {
                        if e.modified.is_some() {
                            time > t.seconds()
                        } else {
                            time.div_euclid(2) > t.seconds().div_euclid(2)
                        }
                    })
            } else {
                !a.has(b'f')
            };
            if update {
                let input = match &meta {
                    None => Input::Stdin,
                    Some(m) if m.is_symlink() => {
                        Input::Bytes(fs::read_link(p)?.into_os_string().into_vec())
                    }
                    Some(_) if dir => Input::Bytes(Vec::new()),
                    Some(_) => Input::File(p.to_owned()),
                };
                let mut item = Item::new(
                    name,
                    input,
                    meta.as_ref().map_or(FILE | 0o600, MetadataExt::mode),
                    time,
                    a.level,
                )?;
                // The DOS field alone loses odd seconds. The directory reader
                // prefers the extended timestamp when present.
                if !a.has(b'X') && meta.is_some() {
                    if let Ok(seconds) = i32::try_from(time) {
                        item.entry.extra.extend(b"UT\x05\x00\x01");
                        item.entry.extra.extend(seconds.to_le_bytes());
                    }
                }
                item.updating = index.is_some();
                if let Some(i) = index {
                    item.entry.comment = std::mem::take(&mut self.items[i].entry.comment);
                    self.items[i] = item
                } else {
                    self.items.push(item)
                }
            }
        }
        if dir && a.has(b'r') {
            for entry in fs::read_dir(p)? {
                self.add(a, &entry?.path(), seen)?
            }
        }
        Ok(())
    }
    fn update(&mut self, a: &Args) -> Result<bool> {
        let original_count = self.items.len();
        if a.has(b'd') {
            let mut kept = Vec::new();
            for item in self.items.drain(..) {
                if matches(&a.paths[1..], &item.entry.name) && a.selected(&item.entry.name) {
                    if !a.has(b'q') {
                        let mut w = io::stdout().lock();
                        w.write_all(b"deleting: ")?;
                        line(&mut w, &item.entry.name)?
                    }
                } else {
                    kept.push(item)
                }
            }
            self.items = kept;
        } else {
            let mut seen = BTreeSet::new();
            for p in &a.paths[1..] {
                self.add(a, path(p), &mut seen)?
            }
        }
        self.read_comment = a.has(b'z');
        if !a.has(b'q') {
            self.progress = Some(if a.paths[0] == b"-" {
                Box::new(io::stderr())
            } else {
                Box::new(io::stdout())
            });
        }
        Ok(
            a.has(b'z')
                || self.items.len() != original_count
                || self.items.iter().any(Item::is_new),
        )
    }
}
fn execute(cmd: &str, argv: impl Iterator<Item = OsString>) -> Result<u8> {
    let mut args = argv.skip(1).map(OsString::into_vec).peekable();
    if args
        .peek()
        .is_some_and(|s| s == b"--help" || (s == b"-h" && cmd != "zipinfo"))
    {
        let usage=match cmd{
"zip"=>"[-rqj0-9] ARCHIVE FILE ...\nAdd files, recurse with -r, or delete matching entries with -d.",
"zipinfo"=>"[-12smlhtTz] ARCHIVE [PATTERN ...]\nList member metadata or use -1 for names.",
"zipnote"=>"[-w] ARCHIVE\nPrint notes or read changes on standard input.",
"zipsplit"=>"[-t] [-n BYTES] [-b DIR] ARCHIVE\nPartition whole members into independent archives.",
_=>"[ARCHIVE]\nWrite the first member of a ZIP or gzip stream.",
};
        return writeln!(io::stdout(), "Usage: {cmd} {usage}").map(|()| 0);
    }
    if cmd == "funzip" {
        let mut input = args.next();
        if input
            .as_ref()
            .is_some_and(|p| p.starts_with(b"-") && p.len() > 1)
        {
            input = args.next()
        }
        return match input {
            Some(p) if p != b"-" => extract_first(File::open(path(&p)).map_err(|e| {
                if e.kind() == io::ErrorKind::NotFound {
                    fail(
                        io::stderr(),
                        &[b"funzip error: cannot find input file\n"],
                        2,
                    )
                } else {
                    e
                }
            })?),
            _ => extract_first(io::stdin().lock()),
        }
        .map(|()| 0);
    }
    let mut a = Args::parse(cmd, args)?;
    if cmd == "zip" && a.paths.is_empty() && !io::stdout().is_terminal() {
        if a.names_stdin {
            // Without an archive operand the archive is stdout and the data
            // stdin, which the names would also need.
            let lines: &[&[u8]] =
                &[b"\nzip error: Invalid command arguments (can't use - and -@ together)\n"];
            return Err(fail(io::stderr(), lines, 16));
        }
        a.paths.extend([b"-".to_vec(), b"-".to_vec()]);
    }
    if a.names_stdin && !a.paths.is_empty() {
        // The archive is always the first operand, wherever -@ stands, and
        // the names read come before the names given as operands. A line's
        // carriage return is dropped; other blanks are part of the name.
        let mut names = Vec::new();
        for line in io::stdin().lock().split(b'\n') {
            let mut line = line?;
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if !line.is_empty() {
                names.push(line)
            }
        }
        a.paths.splice(1..1, names);
    }
    let mut name = a
        .paths
        .first()
        .ok_or_else(|| bad("archive name required"))?
        .clone();
    if name != b"-" && path(&name).extension().is_none() && (cmd == "zip" || !path(&name).exists())
    {
        name.extend(b".zip")
    }
    let dest = path(&name);
    let mut ar = if cmd == "zip" && (name == b"-" || !dest.try_exists()?) {
        Archive::default()
    } else {
        let file = File::open(dest).map_err(|e| {
            if cmd != "zipinfo" || e.kind() != io::ErrorKind::NotFound {
                return e;
            }
            // The listing forms -1 and -2 keep stdout for names only.
            let given = a.paths[0].as_slice();
            let out: Box<dyn Write> = if a.has(b'1') || a.has(b'2') {
                Box::new(io::stderr())
            } else {
                Box::new(io::stdout())
            };
            let lines: &[&[u8]] = &[
                b"zipinfo:  cannot find or open ",
                given,
                b", ",
                given,
                b".zip or ",
                given,
                b".ZIP.\n",
            ];
            fail(out, lines, 9)
        })?;
        Archive::open(file).map_err(|e| {
            if cmd != "zipnote"
                || e.kind() != io::ErrorKind::InvalidData
                || e.to_string() != super::directory::MISSING_END
            {
                return e;
            }
            let lines: &[&[u8]] = &[
                b"zipnote warning: missing end signature--probably not a zip file (did you\n",
                b"zipnote warning: remember to use binary mode when you transferred it?)\n",
                b"zipnote warning: (if you are trying to read a damaged archive try -F)\n",
                b"zipnote error: Zip file structure invalid (",
                &name,
                b")\n",
            ];
            fail(io::stderr(), lines, 3)
        })?
    };
    match cmd {
        "zipinfo" => return ar.info(&name, &a).map(|()| 0),
        "zipsplit" => return ar.split(dest, &a).map(|()| 0),
        "zipnote" if !a.has(b'w') => return ar.notes().map(|()| 0),
        "zipnote" => {
            let mut data = Vec::new();
            io::stdin().read_to_end(&mut data)?;
            ar.edit(&data)?
        }
        _ => {
            if !ar.update(&a)? {
                // Messages go to stderr when the archive itself is stdout.
                let out: Box<dyn Write> = if name == b"-" {
                    Box::new(io::stderr())
                } else {
                    Box::new(io::stdout())
                };
                let lines: &[&[u8]] = &[b"\nzip error: Nothing to do! (", &name, b")\n"];
                return Err(fail(out, lines, 12));
            }
        }
    }
    ar.save(
        dest,
        &(0..ar.items.len()).collect::<Vec<_>>(),
        ar.source.is_some(),
    )?;
    Ok(0)
}
/// Run the ZIP tool `cmd`; `version` is its package's version.
pub fn run(cmd: &str, version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let argv: Vec<OsString> = argv.collect();
    if argv.len() == 2 && argv[1] == "--version" {
        return bu_sys::finish(cmd, bu_diag::print_version(cmd, version));
    }
    match execute(cmd, argv.into_iter()) {
        Ok(status) => status.into(),
        Err(e) => match e.get_ref().and_then(|x| x.downcast_ref::<Exit>()) {
            Some(exit) => exit.0.into(),
            None => {
                eprintln!("{cmd}: {e}");
                ExitCode::FAILURE
            }
        },
    }
}
