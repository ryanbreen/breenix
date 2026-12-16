mod options;
use bu_diag::Diagnostics;
use std::{
    io::{self, BufRead, Read, Write},
    process::ExitCode,
};
fn main() -> ExitCode {
    let diag = Diagnostics("diff");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 2);
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let parsed = match bu_opt::getopt_long(options::OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage(e, 2),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    match run(parsed, &args) {
        Ok(s) => ExitCode::from(s),
        Err(e) => diag.error(e, 2),
    }
}

mod output;
use bu_diff::Format;
use bu_regex::Regex;
use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsString,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
const HELP: &str = "Usage: diff [OPTION]... FILES
Compare two files or directory trees. A dash reads standard input.
  -u -U N -c -C N    unified or context output with N surrounding lines
  -e -n -y -W N      ed, RCS or parallel columns of total width N
  -f, --forward-ed   list edits in input order with the command first
  --left-column --suppress-common-lines    reduce common rows
  -q -s -r -N        brief, report equality, recurse, assume empty files
  -x GLOB -X LIST -S NAME    filter or start directory comparisons
  -i -E -Z -b -w -B -I RE    ignore case, tabs, trailing space, spacing,
                              whitespace, blank lines or matching edits
  -a --binary --strip-trailing-cr    select byte handling
  -p -F RE -L LABEL -t -T --color[=WHEN]   annotate and align output
  --line-format=FMT --changed-group-format=FMT    customize edits
  --from-file=FILE --to-file=FILE    compare several operands
  -d --speed-large-files --horizon-lines=N    tune matching
  --help    show usage    -v, --version    show release
";
type Result<T> = std::result::Result<T, String>;
struct Job<'a> {
    p: bu_opt::Parsed<'a>,
    exclude: Vec<String>,
    ignore: Vec<Regex>,
    functions: Vec<Regex>,
    format: Format,
    tab: usize,
    color: bool,
    active: HashSet<(u64, u64)>,
    header: String,
}
fn input(name: &Path) -> Result<Vec<u8>> {
    let mut data = vec![];
    bu_io::input(name)
        .and_then(|mut f| f.read_to_end(&mut data))
        .map_err(|e| format!("{}: {}", name.display(), bu_diag::file_error(&e)))?;
    Ok(data)
}
fn differ(a: &mut dyn BufRead, b: &mut dyn BufRead) -> io::Result<bool> {
    loop {
        let (x, y) = (a.fill_buf()?, b.fill_buf()?);
        let n = x.len().min(y.len());
        if n == 0 {
            return Ok(x.len() != y.len());
        }
        if x[..n] != y[..n] {
            return Ok(true);
        }
        a.consume(n);
        b.consume(n);
    }
}
fn run(p: bu_opt::Parsed, args: &[std::ffi::OsString]) -> Result<u8> {
    let mut job = Job {
        p,
        exclude: vec![],
        ignore: vec![],
        functions: vec![],
        format: Format::Normal,
        tab: 8,
        color: false,
        active: HashSet::new(),
        header: "diff".into(),
    };
    let mut width = 130;
    let mut style = None;
    for o in &job.p.options {
        if matches!(o.name, "from-file" | "to-file" | "starting-file") {
            continue;
        }
        let v = o
            .value
            .unwrap_or_default()
            .to_str()
            .ok_or("invalid argument")?;
        let num = || {
            v.parse::<usize>()
                .map_err(|_| format!("invalid number '{v}'"))
        };
        let kind = match o.name {
            "short-unified" | "unified" | "unified-lines" => {
                Some(Format::Unified(if v.is_empty() { 3 } else { num()? }))
            }
            "short-context" | "context" | "context-lines" => {
                Some(Format::Context(if v.is_empty() { 3 } else { num()? }))
            }
            "ed" => Some(Format::Ed),
            "forward-ed" => Some(Format::ForwardEd),
            "side-by-side" => Some(Format::SideBySide(0)),
            "normal" => Some(Format::Normal),
            _ => None,
        };
        if let Some(f) = kind {
            let k = std::mem::discriminant(&f);
            if style.replace(k).is_some_and(|s| s != k)
                || matches!(f, Format::ForwardEd)
                    && job.p.options.iter().any(|opt| {
                        matches!(opt.name, "rcs" | "ifdef") || opt.name.ends_with("-format")
                    })
            {
                return Err(concat!(
                    "conflicting output style options\n",
                    "diff: Try 'diff --help' for more information."
                )
                .into());
            }
            job.format = f;
        }
        match o.name {
            "width" => width = num()?,
            "tabsize" => job.tab = num()?,
            "exclude" => job.exclude.push(v.to_owned()),
            "exclude-from" => job.exclude.extend(
                String::from_utf8(input(Path::new(v))?)
                    .map_err(|_| "invalid pattern file")?
                    .lines()
                    .map(str::to_owned),
            ),
            "show-c-function" | "show-function-line" | "ignore-matching-lines" => {
                let re = Regex::new(
                    if o.name == "show-c-function" {
                        "^[a-zA-Z_$]"
                    } else {
                        v
                    },
                    bu_regex::Options {
                        extended: false,
                        ..Default::default()
                    },
                )
                .map_err(|_| format!("invalid regular expression '{v}'"))?;
                if o.name == "ignore-matching-lines" {
                    job.ignore.push(re)
                } else {
                    job.functions.push(re)
                }
            }
            "color" => {
                job.color = bu_color::When::parse(if v.is_empty() { "auto" } else { v })
                    .ok_or("invalid color policy")?
                    .enabled(bu_sys::isatty_fd(1))
            }
            "horizon-lines" => {
                num()?;
            }
            _ => {}
        }
    }
    if width == 0 || width > 1_000_000 || job.tab == 0 || job.tab > 65536 {
        return Err("invalid width or tab size".into());
    }
    if matches!(job.format, Format::SideBySide(_)) {
        job.format = Format::SideBySide(width)
    }
    if style.is_none() && !job.functions.is_empty() {
        job.format = Format::Context(3)
    }
    let mut names = job.p.operands.iter().map(PathBuf::from).collect::<Vec<_>>();
    let from = job.raw("from-file").map(PathBuf::from);
    let to = job.raw("to-file").map(PathBuf::from);
    if from.is_some() && to.is_some() {
        return Err("conflicting --from-file and --to-file options".into());
    }
    if names.is_empty() || (from.is_none() && to.is_none() && names.len() != 2) {
        return Err("expected two file operands".into());
    }
    let pairs: Vec<_> = if let Some(f) = from {
        names.into_iter().map(|n| (f.clone(), n)).collect()
    } else if let Some(t) = to {
        names.into_iter().map(|n| (n, t.clone())).collect()
    } else {
        vec![(names.remove(0), names.remove(0))]
    };
    for s in args {
        if s == "--"
            || job
                .p
                .operands
                .iter()
                .any(|operand| std::ptr::eq(*operand, s.as_os_str()))
        {
            continue;
        }
        job.header.push(' ');
        job.header
            .push_str(&bu_quote::Style::Shell.quote(&s.to_string_lossy()));
    }
    let mut status = 0;
    bu_io::stdout(|out| {
        for (mut a, mut b) in pairs {
            if Path::new(&a).is_dir() != Path::new(&b).is_dir() {
                let (dir, file) = if Path::new(&a).is_dir() {
                    (&mut a, &b)
                } else {
                    (&mut b, &a)
                };
                if let Some(name) = Path::new(file).file_name() {
                    dir.push(name);
                }
            }
            match job.compare(&a, &b, true, out) {
                Ok(n) => status = status.max(n),
                Err(e) => {
                    eprintln!("diff: {e}");
                    status = 2;
                }
            }
        }
        Ok(())
    })
    .map_err(output_error)?;
    Ok(status)
}

fn output_error(e: io::Error) -> String {
    format!("standard output: {}", bu_diag::file_error(&e))
}
impl Job<'_> {
    fn has(&self, key: &str) -> bool {
        self.p.options.iter().any(|o| o.name == key)
    }
    fn val(&self, key: &str) -> Option<&str> {
        self.raw(key)?.to_str()
    }
    fn raw(&self, key: &str) -> Option<&std::ffi::OsStr> {
        self.p.options.iter().rev().find(|o| o.name == key)?.value
    }
    fn compare(
        &mut self,
        left: &Path,
        right: &Path,
        root: bool,
        out: &mut impl Write,
    ) -> Result<u8> {
        let (a, b) = (left.to_string_lossy(), right.to_string_lossy());
        let meta = |s: &Path| {
            if self.has("no-dereference") {
                fs::symlink_metadata(s)
            } else {
                fs::metadata(s)
            }
        };
        let ma = meta(left).ok();
        let mb = meta(right).ok();
        let da = ma.as_ref().is_some_and(fs::Metadata::is_dir);
        let db = mb.as_ref().is_some_and(fs::Metadata::is_dir);
        let emit =
            |out: &mut dyn Write, s: String| out.write_all(s.as_bytes()).map_err(output_error);
        if da || db {
            if da && mb.is_some() && !db || db && ma.is_some() && !da {
                let (d, f) = if da { (&a, &b) } else { (&b, &a) };
                emit(
                    out,
                    format!("File {d} is a directory while file {f} is a regular file\n"),
                )?;
                return Ok(1);
            }
            if !root && !self.has("recursive") {
                emit(out, format!("Common subdirectories: {a} and {b}\n"))?;
                return Ok(0);
            }
            let ids: HashSet<_> = [&ma, &mb]
                .into_iter()
                .flatten()
                .map(|m| (m.dev(), m.ino()))
                .collect();
            if !ids.is_disjoint(&self.active) {
                return Err("recursive directory loop".into());
            }
            self.active.extend(ids.iter().copied());
            let r = self.tree(left, right, root, out);
            for id in ids {
                self.active.remove(&id);
            }
            return r;
        }
        if !root {
            use std::os::unix::fs::FileTypeExt;
            let kind = |m: Option<&fs::Metadata>| {
                let Some(t) = m.map(fs::Metadata::file_type) else {
                    return "absent";
                };
                if t.is_fifo() {
                    "a fifo"
                } else if t.is_socket() {
                    "a socket"
                } else if t.is_char_device() {
                    "a character special file"
                } else if t.is_block_device() {
                    "a block special file"
                } else {
                    "a regular file"
                }
            };
            if [&ma, &mb]
                .into_iter()
                .flatten()
                .any(|m| !m.is_file() && !m.is_symlink())
            {
                emit(
                    out,
                    format!(
                        "File {a} is {} while file {b} is {}\n",
                        kind(ma.as_ref()),
                        kind(mb.as_ref())
                    ),
                )?;
                return Ok(1);
            }
        }
        let open =
            |name: &Path, m: Option<&fs::Metadata>, left: bool| -> Result<Box<dyn BufRead>> {
                if m.is_some_and(|m| m.is_symlink()) {
                    return fs::read_link(name)
                        .map(|v| {
                            Box::new(io::Cursor::new(v.as_os_str().as_encoded_bytes().to_vec()))
                                as Box<dyn BufRead>
                        })
                        .map_err(|e| e.to_string());
                }
                if m.is_none()
                    && name != Path::new("-")
                    && (self.has("new-file") || left && self.has("unidirectional-new-file"))
                    && matches!(meta(name),Err(e) if e.kind()==io::ErrorKind::NotFound)
                {
                    return Ok(Box::new(io::empty()));
                }
                bu_io::input(name.as_os_str())
                    .map_err(|e| format!("{}: {}", name.display(), bu_diag::file_error(&e)))
            };
        let brief = self.has("brief");
        let exact = !self.p.options.iter().any(|o| {
            matches!(
                o.name,
                "ignore-case"
                    | "ignore-blank-lines"
                    | "ignore-matching-lines"
                    | "strip-trailing-cr"
                    | "ignore-all-space"
                    | "ignore-space-change"
                    | "ignore-tab-expansion"
                    | "ignore-trailing-space"
            )
        });
        let forward = matches!(self.format, Format::ForwardEd) && !brief;
        let common_output = !brief
            && (matches!(self.format, Format::SideBySide(_))
                || self.has("ifdef")
                || self.p.options.iter().any(|o| o.name.ends_with("-format")));
        let report = |out: &mut dyn Write, different: bool| -> Result<u8> {
            if different {
                let prefix = if brief { "Files" } else { "Binary files" };
                emit(out, format!("{prefix} {a} and {b} differ\n"))?;
            } else if self.has("report-identical-files") {
                emit(out, format!("Files {a} and {b} are identical\n"))?;
            }
            Ok(different.into())
        };
        let mut first = open(left, ma.as_ref(), true)?;
        if left == right && !common_output {
            return report(out, false);
        }
        let mut second = if left == right {
            None
        } else {
            Some(open(right, mb.as_ref(), false)?)
        };
        let err = |e: io::Error| e.to_string();
        let mut x = vec![];
        let mut y = vec![];
        if let Some(other) = second.as_mut() {
            if brief && exact {
                return report(out, differ(&mut first, other).map_err(err)?);
            }
            first.by_ref().take(8192).read_to_end(&mut x).map_err(err)?;
            other.by_ref().take(8192).read_to_end(&mut y).map_err(err)?;
            if !self.has("text") && (x.contains(&0) || y.contains(&0)) {
                return report(out, x != y || differ(&mut first, other).map_err(err)?);
            }
            // Only regular files can be read again if a long common prefix ends.
            if !common_output
                && !forward
                && x == y
                && left != Path::new("-")
                && right != Path::new("-")
                && ma.as_ref().is_some_and(fs::Metadata::is_file)
                && mb.as_ref().is_some_and(fs::Metadata::is_file)
            {
                if !differ(&mut first, other).map_err(err)? {
                    return report(out, false);
                }
                first = open(left, ma.as_ref(), true)?;
                *other = open(right, mb.as_ref(), false)?;
                x.clear();
                y.clear();
            }
            other.read_to_end(&mut y).map_err(err)?;
        }
        first.read_to_end(&mut x).map_err(err)?;
        if second.is_none() {
            if !self.has("text") && x.iter().take(8192).any(|&c| c == 0) {
                return report(out, false);
            }
            y.clone_from(&x);
        }
        // Forward scripts compare complete lines, but report each missing newline.
        let mut incomplete = false;
        if forward {
            for (path, data) in [(left, &mut x), (right, &mut y)] {
                if !data.is_empty() && !data.ends_with(b"\n") {
                    let mut stderr = io::stderr().lock();
                    stderr.write_all(b"diff: ").map_err(err)?;
                    stderr
                        .write_all(path.as_os_str().as_encoded_bytes())
                        .map_err(err)?;
                    stderr
                        .write_all(b": No newline at end of file\n\n")
                        .map_err(err)?;
                    data.push(b'\n');
                    incomplete = true;
                }
            }
        }
        if !common_output && x == y && !incomplete {
            return report(out, false);
        }
        let ignored = |s: &[u8]| {
            self.ignore
                .iter()
                .any(|re| re.is_match(&String::from_utf8_lossy(s)).unwrap_or(false))
        };
        let d = bu_diff::compare(
            &x,
            &y,
            &bu_diff::Options {
                ignore_case: self.has("ignore-case"),
                ignore_blank: self.has("ignore-blank-lines"),
                ignore: (!self.ignore.is_empty()).then_some(&ignored),
                strip_trailing_cr: self.has("strip-trailing-cr"),
                minimal: self.has("minimal"),
                speed_large_files: self.has("speed-large-files"),
                space: if self.has("ignore-all-space") {
                    bu_diff::Space::All
                } else if self.has("ignore-space-change") {
                    bu_diff::Space::Changes
                } else {
                    bu_diff::Space::Exact
                },
                // The captured diffutils 3.8 -EZ combination uses -Z's comparison.
                tab_width: (self.has("ignore-tab-expansion") && !self.has("ignore-trailing-space"))
                    .then_some(self.tab),
                trim_end: self.has("ignore-trailing-space"),
                horizon: self.val("horizon-lines").and_then(|s| s.parse().ok()),
            },
        );
        let different = d.different();
        if brief {
            return report(out, different);
        }
        {
            let bytes = self.render(&d, left, right)?;
            if !root && !bytes.is_empty() {
                let mut labels = self
                    .p
                    .options
                    .iter()
                    .filter(|o| o.name == "label")
                    .filter_map(|o| o.value?.to_str());
                let left = bu_quote::Style::Shell.quote(labels.next().unwrap_or(&a));
                let right = bu_quote::Style::Shell.quote(labels.next().unwrap_or(&b));
                emit(out, format!("{} {left} {right}\n", self.header))?;
            }
            out.write_all(&bytes).map_err(output_error)?;
        }
        if !different && self.has("report-identical-files") {
            emit(out, format!("Files {a} and {b} are identical\n"))?
        }
        Ok(if incomplete { 2 } else { different.into() })
    }
    fn tree(&mut self, a: &Path, b: &Path, root: bool, out: &mut impl Write) -> Result<u8> {
        let mut entries = BTreeMap::<OsString, [Option<OsString>; 2]>::new();
        let fold = self
            .p
            .options
            .iter()
            .rev()
            .find(|o| o.name.ends_with("ignore-file-name-case"))
            .is_some_and(|o| o.name == "ignore-file-name-case");
        for (i, dir) in [a, b].into_iter().enumerate() {
            let list = match fs::read_dir(dir) {
                Ok(l) => l,
                Err(e) if !root && e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("{}: {}", dir.display(), bu_diag::file_error(&e))),
            };
            for item in list {
                let name = item.map_err(|e| e.to_string())?.file_name();
                if self.exclude.iter().any(|p| bu_walk::matches(p, &name))
                    || root
                        && self
                            .raw("starting-file")
                            .is_some_and(|s| name.as_os_str() < s)
                {
                    continue;
                }
                let key = if fold {
                    name.to_str()
                        .map(|n| OsString::from(n.to_lowercase()))
                        .unwrap_or_else(|| name.to_ascii_lowercase())
                } else {
                    name.clone()
                };
                entries.entry(key).or_default()[i] = Some(name);
            }
        }
        let mut status = 0;
        for [l, r] in entries.into_values() {
            let name = l.as_ref().or(r.as_ref()).unwrap();
            if (l.is_none() || r.is_none())
                && !self.has("new-file")
                && !(l.is_none() && self.has("unidirectional-new-file"))
            {
                let dir = if l.is_some() { a } else { b };
                writeln!(out, "Only in {}: {}", dir.display(), name.to_string_lossy())
                    .map_err(output_error)?;
                status = status.max(1);
                continue;
            }
            let left = Path::new(a).join(l.as_ref().unwrap_or(name));
            let right = Path::new(b).join(r.as_ref().unwrap_or(name));
            match self.compare(&left, &right, false, out) {
                Ok(n) => status = status.max(n),
                Err(e) => {
                    eprintln!("diff: {e}");
                    status = 2;
                }
            }
        }
        Ok(status)
    }
}
