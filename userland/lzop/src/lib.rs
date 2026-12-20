//! lzop. The interface comes from the option list and the observed behavior
//! of lzop 1.04. docs/lzop-format.md describes the file format.
#![forbid(unsafe_code)]
mod options;
mod output;

use bu_diag::file_error;
use bu_lzo::{After, Error, Header, Reader, Sums, Work, MULTIPART};
use bu_time::{Timestamp, Zone};
use options::{Mode, Names, Options, Warnings};
use output::{Destination, Finished, Id, Output, Refusal};
use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    fs::{self, File, Metadata},
    io::{self, BufReader, IsTerminal, Read, Write},
    os::{
        fd::AsFd,
        unix::{ffi::OsStrExt, ffi::OsStringExt, fs::MetadataExt},
    },
    path::{Path, PathBuf},
    process::ExitCode,
    time::{SystemTime, UNIX_EPOCH},
};

const REGULAR: u32 = 0o100000;
const FORMAT: u32 = 0o170000;

/// Ordered by how much each weighs in the exit status.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Status {
    Success,
    Warning,
    Failure,
}

enum Failure {
    /// The compressed data or the input file.
    Input(Error),
    Output(io::Error),
}

impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        Self::Input(e)
    }
}

/// One input file, or standard input.
struct Source<'a> {
    path: Option<&'a Path>,
    meta: Option<Metadata>,
}

impl Source<'_> {
    fn name(&self) -> &[u8] {
        self.path
            .map_or(b"<stdin>", |path| path.as_os_str().as_bytes())
    }
}

/// What the name of a member's output file comes from.
enum Origin {
    Unknown,
    Input,
    /// The compressed file. The name is relative to this directory.
    Stored(PathBuf),
}

/// How one input names its members.
struct Naming {
    /// Each member has a file of its own.
    files: bool,
    warned: bool,
    names: Names,
}

#[derive(Default)]
struct Totals {
    rows: u64,
    plain: u64,
    packed: u64,
}

struct Run {
    opts: Options,
    work: Work,
    status: Status,
    totals: Totals,
    /// Inputs that passed -t.
    tested: u64,
    /// The reference ends the whole run at an input that ends too soon.
    stop: bool,
    /// Members tested or written to one shared output, and the metadata of
    /// the last one.
    members: u64,
    meta: Attributes,
    /// Inputs to remove once their output is complete.
    done: Vec<(PathBuf, Id)>,
    /// The files that the operands name. Output must not replace them.
    inputs: HashSet<Id>,
    /// An input of the current output had other bytes after its last member.
    /// They could be a lost member, so no file is replaced or removed.
    leftover: bool,
}

/// The permissions and modification time of a new file.
#[derive(Clone, Copy, Default)]
struct Attributes {
    mode: Option<u32>,
    time: Option<SystemTime>,
}

/// Names can hold any bytes, so messages are built from byte strings.
fn print(parts: &[&[u8]]) {
    if let Ok(mut err) = bu_sys::stderr() {
        let _ = err.write_all(&parts.concat());
    }
}

fn id(meta: &Metadata) -> Id {
    (meta.dev(), meta.ino())
}

fn bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_bytes()
}

fn joined(stem: &[u8], suffix: &[u8]) -> PathBuf {
    OsString::from_vec([stem, suffix].concat()).into()
}

/// Suffixes that lzop recognizes in any letter case, with what replaces them.
const SUFFIXES: [(&[u8], &[u8]); 3] = [(b".lzo", b""), (b".lzop", b""), (b".tzo", b".tar")];

/// The relative path that a header stores. A name with an empty, `.`, or `..`
/// component counts as absent, so output cannot leave the chosen directory.
fn stored(name: &[u8], whole: bool) -> Option<PathBuf> {
    let name = name.strip_prefix(b"/").unwrap_or(name);
    let mut parts = name.split(|b| *b == b'/');
    if name.contains(&0) || parts.any(|part| matches!(part, b"" | b"." | b"..")) {
        return None;
    }
    let kept = if whole {
        name
    } else {
        name.rsplit(|b| *b == b'/').next()?
    };
    Some(OsStr::from_bytes(kept).into())
}

impl Run {
    fn error(&mut self, name: &[u8], reason: &str) {
        self.status = Status::Failure;
        print(&[b"lzop: ", name, b": ", reason.as_bytes(), b"\n"]);
    }

    fn warning(&mut self, name: &[u8], reason: &[u8]) {
        if self.opts.warnings == Warnings::Ignore {
            return;
        }
        self.status = self.status.max(Status::Warning);
        if self.opts.warnings == Warnings::Show && !self.opts.quiet {
            print(&[b"lzop: ", name, b": warning: ", reason, b"\n"]);
        }
    }

    fn failure(&mut self, name: &[u8], target: &[u8], failure: &Failure) {
        match failure {
            Failure::Input(Error::Truncated) => {
                self.status = Status::Failure;
                self.stop = true;
                print(&[b"lzop: unexpected end of file: ", name, b"\n"]);
            }
            Failure::Input(Error::Io(e)) => self.error(name, &file_error(e)),
            Failure::Input(e) => self.error(name, &e.to_string()),
            Failure::Output(e) => {
                self.stop = true;
                self.error(target, &file_error(e));
            }
        }
    }

    /// The replacement for a known suffix of `name`, after a nonempty stem.
    fn known_suffix(&self, name: &[u8]) -> Option<(usize, &'static [u8], Vec<u8>)> {
        if let Some(suffix) = &self.opts.suffix {
            if name.len() > suffix.len() && name.ends_with(suffix) {
                return Some((name.len() - suffix.len(), b"", b"user".to_vec()));
            }
        }
        SUFFIXES.iter().find_map(|(suffix, extension)| {
            let stem = name.len().checked_sub(suffix.len()).filter(|n| *n > 0)?;
            let found = name[stem..].eq_ignore_ascii_case(suffix);
            found.then(|| (stem, *extension, suffix.to_vec()))
        })
    }

    /// Where a member goes.
    fn plain_path(&self, input: &Path, header: &Header, names: Names) -> (PathBuf, Origin) {
        let base = match &self.opts.dir {
            Some(dir) => dir.as_path(),
            None => input.parent().unwrap_or(Path::new("")),
        };
        if names != Names::Input {
            if let Some(path) = stored(&header.name, names == Names::Path) {
                return (base.join(path), Origin::Stored(base.to_owned()));
            }
        }
        let name = input.file_name().unwrap_or_default().as_bytes();
        match self.known_suffix(name) {
            Some((stem, extension, _)) => {
                (base.join(joined(&name[..stem], extension)), Origin::Input)
            }
            _ => (base.join(joined(name, b".raw")), Origin::Unknown),
        }
    }

    fn open(&mut self, path: &Path) -> Option<(File, Metadata)> {
        let opened = fs::metadata(path).and_then(|meta| {
            // Opening a FIFO would wait for a writer.
            if !meta.is_file() {
                return Ok(None);
            }
            File::open(path).map(|file| Some((file, meta)))
        });
        match opened {
            Ok(Some(pair)) => return Some(pair),
            Ok(None) => self.warning(bytes(path), b"not a regular file -- skipped"),
            Err(e) => {
                let reason = format!("can't open input file: {}", file_error(&e));
                self.error(bytes(path), &reason);
            }
        }
        None
    }

    /// Create the output file. The message says why it was skipped.
    fn create(&mut self, source: &Source, target: &Path, root: Option<&Path>) -> Option<Output> {
        let destination = Destination {
            target,
            force: self.opts.force,
            inputs: &self.inputs,
            root,
        };
        match destination.create() {
            Ok(output) => return Some(output),
            Err(Refusal::Input(other)) if source.meta.as_ref().map(id) == Some(other) => {
                let verb = match self.opts.mode {
                    Mode::Compress => "can't compress to same file",
                    _ => "can't decompress to same file",
                };
                self.error(source.name(), verb);
            }
            Err(Refusal::Input(_)) => {
                self.error(bytes(target), "is another input file; not overwritten");
            }
            Err(Refusal::Io(e)) => self.refused(target, &e),
        }
        None
    }

    fn refused(&mut self, target: &Path, e: &io::Error) {
        if e.kind() == io::ErrorKind::AlreadyExists {
            self.error(bytes(target), "already exists; not overwritten");
        } else {
            let reason = format!("can't open output file: {}", file_error(e));
            self.error(bytes(target), &reason);
        }
    }

    fn compress(
        &mut self,
        input: impl Read,
        source: &Source,
        out: &mut Output,
        several: bool,
    ) -> Result<(), Failure> {
        let name = match source.path {
            None => Vec::new(),
            Some(path) => {
                let whole = bytes(path);
                let start = whole.iter().take_while(|b| **b == b'/').count();
                let relative = &whole[start..];
                let relative = relative.strip_prefix(b"./").unwrap_or(relative);
                let path = (self.opts.names == Names::Path)
                    .then(|| stored(relative, true))
                    .flatten()
                    .unwrap_or_else(|| path.file_name().unwrap_or_default().into());
                path.into_os_string().into_vec()
            }
        };
        let (plain, packed) = if self.opts.crc {
            (bu_lzo::CRC_PLAIN, bu_lzo::CRC_PACKED)
        } else {
            (bu_lzo::ADLER_PLAIN, bu_lzo::ADLER_PACKED)
        };
        let mut flags = bu_lzo::UNIX;
        for (wanted, flag) in [
            (self.opts.sums >= 1, plain),
            (self.opts.sums >= 2, packed),
            (self.opts.crc, bu_lzo::HEADER_CRC),
            (source.path.is_none(), bu_lzo::FROM_STDIN),
            (out.is_stdout(), bu_lzo::TO_STDOUT),
            (several, MULTIPART),
            (name.contains(&b'/'), bu_lzo::PATH),
        ] {
            if wanted {
                flags |= flag;
            }
        }
        let now = || {
            let now = SystemTime::now().duration_since(UNIX_EPOCH);
            now.map_or(0, |t| t.as_secs())
        };
        let (method, level) = match self.opts.level {
            1 => (2, 1),
            2..=6 => (1, 5),
            level => (3, level),
        };
        let header = Header {
            method,
            level,
            flags,
            filter: self.opts.filter,
            mode: source.meta.as_ref().map_or(0, |m| m.mode()),
            mtime: source
                .meta
                .as_ref()
                .map_or_else(now, |m| m.mtime().try_into().unwrap_or(0)),
            name: if name.len() < 256 { name } else { Vec::new() },
        };
        let mut failed = None;
        let mut writer = output::Tracked {
            inner: out,
            failed: &mut failed,
        };
        let result = bu_lzo::encode(input, &mut writer, &header);
        match (result, failed) {
            (_, Some(e)) => Err(Failure::Output(e)),
            (Err(e), None) => Err(Failure::Input(Error::Io(e))),
            (Ok(()), None) => Ok(()),
        }
    }

    /// Announce the work on one member. A test leaves the line open.
    fn begin(&self, source: &Source, target: &[u8]) {
        let verbose = self.opts.verbose;
        match self.opts.mode {
            _ if self.opts.quiet => {}
            Mode::Test => {
                if verbose > 1 {
                    print(&[b"testing ", source.name(), b" [", target, b"]"]);
                } else {
                    print(&[b"testing ", source.name()]);
                }
            }
            _ if verbose == 0 => {}
            _ => self.announce(source, target),
        }
    }

    /// Decode the blocks of one member, and write them if there is an output.
    fn member<R: Read>(
        &mut self,
        reader: &mut Reader<R>,
        mut out: Option<&mut Output>,
    ) -> Result<(), Failure> {
        while let Some(block) = reader.block(&mut self.work)? {
            if let Some(out) = &mut out {
                out.write_all(block).map_err(Failure::Output)?;
            }
        }
        Ok(())
    }

    fn attributes(&self, source: &Source, header: Option<&Header>) -> Attributes {
        let mut mode = source.meta.as_ref().map(MetadataExt::mode);
        let mut time = source.meta.as_ref().and_then(|m| m.modified().ok());
        if let Some(header) = header {
            if self.opts.restore_mode && header.mode & FORMAT == REGULAR {
                mode = Some(header.mode);
            }
            if self.opts.restore_time && header.mtime != 0 {
                let stored = std::time::Duration::from_secs(header.mtime);
                time = UNIX_EPOCH.checked_add(stored).or(time);
            }
        }
        Attributes { mode, time }
    }

    /// Complete one output. Adds it to `waiting` if it still needs its name.
    fn finish(
        &mut self,
        output: Output,
        meta: Attributes,
        owner: Option<&Metadata>,
        waiting: &mut Vec<Finished>,
    ) -> bool {
        let target = output.target();
        let e = match output.finish(owner, meta.mode, meta.time) {
            Ok(finished) => {
                waiting.extend(finished);
                return true;
            }
            Err(e) => e,
        };
        match target {
            Some(target) => self.refused(&target, &e),
            // The error that stopped the run has been reported already.
            None if self.stop => {}
            None => self.error(b"<stdout>", &file_error(&e)),
        }
        false
    }

    /// Give the finished files their names together, or not at all.
    fn publish(&mut self, mut waiting: Vec<Finished>) -> bool {
        if self.leftover {
            waiting.iter_mut().for_each(Finished::keep_existing);
        }
        let Err(errors) = output::publish(&waiting) else {
            return true;
        };
        for (target, e) in errors {
            if self.leftover && e.kind() == io::ErrorKind::AlreadyExists {
                self.error(bytes(target), "not replaced because of the garbage");
            } else {
                self.refused(target, &e);
            }
        }
        false
    }

    fn finish_one(&mut self, output: Output, meta: Attributes, owner: Option<&Metadata>) -> bool {
        let mut waiting = Vec::new();
        self.finish(output, meta, owner, &mut waiting) && self.publish(waiting)
    }

    /// Where the names of the members of one input come from, at first.
    fn naming(&self, source: &Source) -> Naming {
        // The reference ignores -N when the members share one output.
        let files = source.path.is_some() && !self.opts.stdout && self.opts.output.is_none();
        Naming {
            files,
            warned: false,
            names: match self.opts.mode {
                Mode::Test => self.opts.names,
                _ if files => self.opts.names,
                _ => Names::Input,
            },
        }
    }

    /// The name of the next member, which is the first one if `first` is set.
    fn name(
        &mut self,
        source: &Source,
        header: &Header,
        first: bool,
        naming: &mut Naming,
    ) -> (PathBuf, Origin) {
        let several = !first || header.flags & MULTIPART != 0;
        if several && naming.names == Names::Input && !naming.warned {
            naming.warned = true;
            let reason: &[u8] = if naming.files && self.opts.mode != Mode::Test {
                b"multipart archive -- restoring file names"
            } else {
                b"this is a multipart archive (try option '-N')"
            };
            self.warning(source.name(), reason);
            if naming.files {
                naming.names = Names::Stored;
            }
        }
        match source.path.filter(|_| naming.files) {
            Some(path) => self.plain_path(path, header, naming.names),
            None => ("<stdout>".into(), Origin::Unknown),
        }
    }

    /// Decompress or test the members of one input.
    fn decompress(
        &mut self,
        input: impl Read,
        source: &Source,
        single: &mut Option<Output>,
    ) -> bool {
        // As in the reference, -F does not weaken a test.
        let sums = if self.opts.sums == 0 && self.opts.mode != Mode::Test {
            Sums::Skip
        } else {
            Sums::Check
        };
        let mut reader = Reader::new(BufReader::new(input), sums);
        // The header takes a step too, so each input has at least one.
        let opened = self.work.charge().and_then(|()| reader.first());
        let mut header = match opened {
            Ok(header) => header,
            Err(e) => {
                self.failure(source.name(), b"", &e.into());
                return false;
            }
        };
        let to_files = self.opts.mode == Mode::Decompress && single.is_none();
        let mut naming = self.naming(source);
        let mut first = true;
        let mut good = true;
        // No member reaches its target before the last one has passed.
        let mut waiting = Vec::new();
        loop {
            let (path, origin) = self.name(source, &header, first, &mut naming);
            let mut own = None;
            let mut skipped = false;
            let mut target = bytes(&path).to_vec();
            if let Some(single) = single {
                target = single.display();
            }
            if to_files {
                match &origin {
                    Origin::Unknown => self.error(source.name(), "unknown suffix -- ignored"),
                    Origin::Input => own = self.create(source, &path, None),
                    Origin::Stored(root) => own = self.create(source, &path, Some(root)),
                }
                skipped = own.is_none();
            }
            let result = if skipped {
                good = false;
                if !self.opts.quiet {
                    print(&[b"skipping ", source.name(), b" [", &target, b"]\n"]);
                }
                loop {
                    match reader.skip() {
                        Ok(Some(_)) => {}
                        Ok(None) => break Ok(()),
                        Err(e) => break Err(e.into()),
                    }
                }
            } else {
                self.begin(source, &target);
                let out = own.as_mut().or(single.as_mut());
                self.member(&mut reader, out)
            };
            let shown = !skipped
                && !self.opts.quiet
                && (self.opts.mode == Mode::Test || self.opts.verbose > 0);
            if let Err(e) = result {
                if shown && self.opts.mode == Mode::Test {
                    print(&[b"\n"]);
                }
                self.failure(source.name(), &target, &e);
                if shown && !self.stop {
                    print(&[b" FAILED\n"]);
                }
                return false;
            }
            if shown && self.opts.mode == Mode::Test {
                print(&[b" OK\n"]);
            }
            let meta = self.attributes(source, Some(&header));
            if let Some(output) = own {
                if !self.finish(output, meta, source.meta.as_ref(), &mut waiting) {
                    return false;
                }
            } else if !skipped {
                self.members += 1;
                self.meta = meta;
            }
            let several = !first || header.flags & MULTIPART != 0;
            first = false;
            match reader.after() {
                // A member that failed keeps the others from their names.
                Ok(After::End) => return good && self.publish(waiting),
                Ok(After::Garbage { cut }) => {
                    self.warning(source.name(), b"ignoring trailing garbage in lzop file");
                    self.leftover = true;
                    let saves =
                        to_files || single.as_ref().is_some_and(|output| !output.is_stdout());
                    if saves && (cut || several) {
                        self.error(source.name(), "a later member is damaged; nothing restored");
                        return false;
                    }
                    return good && self.publish(waiting);
                }
                Ok(After::Member(next)) => header = next,
                Err(e) => {
                    self.failure(source.name(), b"", &e.into());
                    return false;
                }
            }
        }
    }

    fn row(&mut self, name: &[u8], header: &Header, plain: u64, packed: u64) -> io::Result<()> {
        let mut out = bu_sys::Stdout;
        let long = self.opts.verbose > 0;
        if self.totals.rows == 0 && !self.opts.quiet {
            out.write_all(if long {
                b"Method         Length    Packed  Ratio     Date    Time   Name\n\
------         ------    ------  -----     ----    ----   ----\n"
            } else {
                &b"method      compressed  uncompr. ratio uncompressed_name\n"[..]
            })?;
        }
        self.totals.rows += 1;
        self.totals.plain += plain;
        self.totals.packed += packed;
        let method = match header.method {
            1 => "LZO1X-1".into(),
            2 => "LZO1X-1(15)".into(),
            _ => format!("LZO1X-999/{}", header.level),
        };
        let ratio = ratio(plain, packed);
        let mut line = if long {
            let zone = std::env::var("TZ").ok();
            let zone = Zone::load(zone.as_deref()).unwrap_or_else(|_| Zone::utc());
            let date = i64::try_from(header.mtime)
                .ok()
                .and_then(|t| Timestamp::new(t, 0).ok())
                .and_then(|t| zone.format(t, "%Y-%m-%d %H:%M").ok())
                .unwrap_or_else(|| "-".into());
            format!("{method:<11}{plain:>10}{packed:>10} {ratio:>5.1}%  {date}  ")
        } else {
            format!("{method:<11}{packed:>10}{plain:>10} {ratio:>5.1}% ")
        }
        .into_bytes();
        line.extend_from_slice(name);
        line.push(b'\n');
        out.write_all(&line)
    }

    fn list(&mut self, input: impl Read, source: &Source) -> Result<(), Failure> {
        let mut reader = Reader::new(BufReader::new(input), Sums::Skip);
        let mut header = reader.first()?;
        let mut naming = self.naming(source);
        let mut first = true;
        loop {
            let (name, _) = self.name(source, &header, first, &mut naming);
            first = false;
            let (mut plain, mut packed) = (0, 0);
            while let Some(sizes) = reader.skip()? {
                plain += u64::from(sizes.plain);
                packed += u64::from(sizes.packed);
            }
            self.row(bytes(&name), &header, plain, packed)
                .map_err(Failure::Output)?;
            match reader.after()? {
                After::Member(next) => header = next,
                After::End => return Ok(()),
                After::Garbage { .. } => {
                    self.warning(source.name(), b"ignoring trailing garbage in lzop file");
                    return Ok(());
                }
            }
        }
    }

    fn total(&self) -> io::Result<()> {
        let Totals {
            rows,
            plain,
            packed,
        } = self.totals;
        if rows < 2 || self.opts.quiet {
            return Ok(());
        }
        let ratio = ratio(plain, packed);
        let mut out = bu_sys::Stdout;
        if self.opts.verbose > 0 {
            writeln!(out, "{:14}-------   -------  -----{:20}----", "", "")?;
            writeln!(
                out,
                "{:11}{plain:>10}{packed:>10} {ratio:>5.1}%{:20}{rows} files",
                "", ""
            )
        } else {
            writeln!(
                out,
                "{:11}{packed:>10}{plain:>10} {ratio:>5.1}% (totals -- {rows} files)",
                ""
            )
        }
    }

    fn announce(&self, source: &Source, target: &[u8]) {
        let words: [&[u8]; 2] = match (self.opts.mode, self.opts.unlink && source.path.is_some()) {
            (Mode::Compress, false) => [b"compressing ", b" into "],
            (Mode::Compress, true) => [b"replacing ", b" with "],
            (_, false) => [b"decompressing ", b" into "],
            (_, true) => [b"restoring ", b" into "],
        };
        print(&[words[0], source.name(), words[1], target, b"\n"]);
    }

    /// One input. `single` is the output that all inputs share, if any.
    fn convert(
        &mut self,
        input: impl Read,
        source: &Source,
        single: &mut Option<Output>,
        several: bool,
    ) -> bool {
        match self.opts.mode {
            Mode::List => match self.list(input, source) {
                Ok(()) => true,
                Err(e) => {
                    self.failure(source.name(), b"<stdout>", &e);
                    false
                }
            },
            Mode::Compress => {
                let mut own = None;
                if single.is_none() {
                    let path = source.path.unwrap_or(Path::new(""));
                    let name = match &self.opts.dir {
                        Some(dir) => dir.join(path.file_name().unwrap_or_default()),
                        None => path.to_owned(),
                    };
                    let suffix = self.opts.suffix.as_deref().unwrap_or(b".lzo");
                    own = self.create(source, &joined(bytes(&name), suffix), None);
                    if own.is_none() {
                        return false;
                    }
                }
                let Some(out) = own.as_mut().or(single.as_mut()) else {
                    return false;
                };
                let target = out.display();
                self.begin(source, &target);
                if let Err(e) = self.compress(input, source, out, several) {
                    self.failure(source.name(), &target, &e);
                    if self.opts.verbose > 0 && !self.opts.quiet && !self.stop {
                        print(&[b" FAILED\n"]);
                    }
                    return false;
                }
                let meta = self.attributes(source, None);
                if let Some(output) = own {
                    return self.finish_one(output, meta, source.meta.as_ref());
                }
                self.members += 1;
                self.meta = meta;
                true
            }
            _ => {
                let good = self.decompress(input, source, single);
                if good && self.opts.mode == Mode::Test {
                    self.tested += 1;
                }
                good
            }
        }
    }

    fn file(&mut self, path: &Path, single: &mut Option<Output>, several: bool) -> bool {
        if self.opts.mode == Mode::Compress && single.is_none() {
            if let Some((_, _, suffix)) = self.known_suffix(bytes(path)) {
                let reason = [b"already has ", &suffix[..], b" suffix -- unchanged"].concat();
                self.warning(bytes(path), &reason);
                return false;
            }
        }
        let Some((input, meta)) = self.open(path) else {
            return false;
        };
        let id = id(&meta);
        self.inputs.insert(id);
        let source = Source {
            path: Some(path),
            meta: Some(meta),
        };
        if single.is_none() {
            self.leftover = false;
        }
        let good = self.convert(input, &source, single, several) && !self.leftover;
        if good && self.opts.unlink && matches!(self.opts.mode, Mode::Compress | Mode::Decompress) {
            self.done.push((path.to_owned(), id));
            if single.is_none() {
                self.remove_inputs();
            }
        }
        good
    }

    fn remove_inputs(&mut self) {
        for (path, id) in std::mem::take(&mut self.done) {
            match output::remove_input(&path, id) {
                Ok(true) => {
                    self.inputs.remove(&id);
                }
                Ok(false) => {}
                Err(e) => self.error(bytes(&path), &file_error(&e)),
            }
        }
    }

    fn all(&mut self, files: &[&OsStr]) {
        let standard = files.is_empty() || files == ["-"];
        let converts = matches!(self.opts.mode, Mode::Compress | Mode::Decompress);
        let mut single = None;
        if converts {
            // Output replaces files one input at a time, so the later inputs
            // have to be known before the first one.
            let named = files.iter().filter_map(|f| fs::metadata(f).ok());
            self.inputs = named.map(|meta| id(&meta)).collect();
            if let Some(target) = self.opts.output.clone() {
                let source = Source {
                    path: files.first().map(Path::new).filter(|_| !standard),
                    meta: files.first().and_then(|f| fs::metadata(f).ok()),
                };
                // Report an unreadable only input before touching the output.
                if let ([file], false) = (files, standard) {
                    if self.open(Path::new(file)).is_none() {
                        return;
                    }
                }
                single = self.create(&source, &target, None);
                if single.is_none() {
                    return;
                }
            } else if self.opts.stdout || standard {
                if self.opts.mode == Mode::Compress
                    && !self.opts.force
                    && io::stdout().is_terminal()
                {
                    self.error(b"<stdout>", "compressed data not written to a terminal");
                    return;
                }
                single = Some(Output::stdout());
            }
        }
        if standard {
            let meta = bu_sys::stdin()
                .and_then(|f| f.as_fd().try_clone_to_owned())
                .and_then(|f| File::from(f).metadata());
            let source = Source {
                path: None,
                meta: meta.ok().filter(Metadata::is_file),
            };
            match bu_sys::stdin() {
                Ok(input) => {
                    self.convert(input, &source, &mut single, false);
                }
                Err(e) => self.error(b"<stdin>", &file_error(&e)),
            }
        } else {
            let several = files.len() > 1 && single.is_some();
            for file in files {
                if self.stop {
                    break;
                }
                self.file(Path::new(file), &mut single, several);
            }
        }
        if let Some(output) = single {
            // One failed input keeps the old file and the inputs. An input
            // skipped with a warning does not count, unless it is the only kind.
            let good = self.status != Status::Failure;
            // Bytes sent to standard output cannot be taken back.
            if good && self.members > 0 || output.is_stdout() {
                let exact = self.members == 1 && files.len() == 1 && !standard;
                let mut meta = Attributes::default();
                let mut owner = None;
                if exact {
                    meta = self.meta;
                    owner = fs::metadata(files[0]).ok();
                }
                let complete = self.finish_one(output, meta, owner.as_ref());
                // Other bytes in one input keep the others too.
                if complete && good && !self.leftover {
                    self.remove_inputs();
                }
            }
        }
        let summary = self.opts.mode == Mode::Test && self.opts.verbose > 0 && !self.opts.quiet;
        if summary && self.members > 1 && self.tested > 0 {
            let mut line = match self.tested {
                1 => "1 file was successfully tested".to_owned(),
                n => format!("{n} files were successfully tested"),
            };
            if self.members != self.tested {
                line += &format!(" [containing {} files]", self.members);
            }
            print(&[line.as_bytes(), b"\n"]);
        }
    }
}

fn ratio(plain: u64, packed: u64) -> f64 {
    if plain == 0 {
        0.0
    } else {
        100.0 * packed as f64 / plain as f64
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics("lzop");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let (opts, files) = match options::parse(&args) {
        Ok(parsed) => parsed,
        Err(e) => return diag.usage_os(&e, 1),
    };
    match opts.mode {
        Mode::Help => return diag.help(options::HELP, 0),
        Mode::Version => return diag.version(env!("CARGO_PKG_VERSION"), 0),
        Mode::License => {
            let mut out = bu_diag::Reports::default();
            out.line(format_args!(
                "{}\n{}",
                bu_diag::version_line("lzop", env!("CARGO_PKG_VERSION")),
                bu_diag::LICENSE.trim_end()
            ));
            return out.finish(&diag, ExitCode::SUCCESS);
        }
        _ => {}
    }
    if files.is_empty() && io::stdin().is_terminal() {
        return diag.usage("nothing to do !", 1);
    }
    if let Some(dir) = opts.dir.as_ref().filter(|dir| !dir.as_os_str().is_empty()) {
        let reason = match fs::metadata(dir) {
            Ok(meta) if meta.is_dir() => None,
            Ok(_) => Some("Not a directory".into()),
            Err(e) => Some(file_error(&e)),
        };
        if let Some(reason) = reason {
            print(&[
                b"lzop: ",
                bytes(dir),
                b": invalid path: ",
                reason.as_bytes(),
                b"\n",
            ]);
            return ExitCode::FAILURE;
        }
    }
    let limit = std::env::var_os("BTEST_STEP_LIMIT").and_then(|n| n.to_str()?.parse().ok());
    let mut run = Run {
        opts,
        work: limit.map(Work::limited).unwrap_or_default(),
        status: Status::Success,
        totals: Totals::default(),
        tested: 0,
        stop: false,
        members: 0,
        meta: Attributes::default(),
        done: Vec::new(),
        inputs: HashSet::new(),
        leftover: false,
    };
    run.all(&files);
    if let Err(e) = run.total() {
        run.error(b"<stdout>", &file_error(&e));
    }
    if limit.is_some() {
        print(&[format!("BTEST_STEPS={}\n", run.work.steps).as_bytes()]);
    }
    match run.status {
        Status::Success => ExitCode::SUCCESS,
        Status::Failure => ExitCode::from(1),
        Status::Warning => ExitCode::from(2),
    }
}
