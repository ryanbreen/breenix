//! zip(1): choose files and entries, then write the archive that results.
//! The old archive stays in place until the new one is complete and tested,
//! and -m deletes files only after that.
use super::options::{self, Mode, Options, Unicode};
use super::record::{Output, Verb};
use super::report::{Progress, Report};
use super::volumes::{Source, Volumes};
use super::*;
use std::collections::BTreeMap;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(super) const NOT_FOUND: &str = "File not found or no read permission";
const NO_OUTPUT: &str = "Could not create output file";
const BAD_TEST: &str =
    "Zip file invalid, could not spawn unzip, or wrong unzip (original files unmodified)";

pub(super) fn run(version: &str, argv: Vec<Vec<u8>>) -> Result<u8> {
    let o = match Options::parse(argv.into_iter()) {
        Ok(o) => o,
        Err(mut lines) => {
            let reason = lines.pop().unwrap_or_default();
            let mut text = Vec::new();
            for line in lines {
                text.extend([b"\tzip warning: ", &line[..], b"\n"].concat());
            }
            text.extend(b"\nzip error: Invalid command arguments (");
            text.extend(reason);
            return Err(fail(io::stdout(), &[&text, b")\n"], 16));
        }
    };
    let mut out = io::stdout().lock();
    let bare = o.paths.is_empty() && o.typed.len() == 1;
    if o.has("h") || o.has("H") || o.has("?") {
        return line(&mut out, options::HELP.as_bytes()).map(|()| 0);
    }
    if o.has("h2") {
        return line(&mut out, options::MORE.as_bytes()).map(|()| 0);
    }
    if o.has("L") {
        let text = "zip is part of Wonderland. You may use, copy, change, and share it under\nthe MIT License or the Apache License 2.0, whichever you prefer.\nIt comes without warranty of any kind.\n";
        return out.write_all(text.as_bytes()).map(|()| 0);
    }
    if o.has("so") {
        return out.write_all(options::listing().as_bytes()).map(|()| 0);
    }
    if o.has("v") && bare {
        bu_diag::print_version("zip", version)?;
        writeln!(
            out,
            "Methods: store, deflate, and bzip2\nZIP64 and split archives: yes\nEncryption: no"
        )?;
        for name in ["ZIPOPT", "ZIP"] {
            let value = std::env::var_os(name).map_or(b"[none]".to_vec(), OsString::into_vec);
            line(&mut out, &[name.as_bytes(), b": ", &value].concat())?;
        }
        return Ok(0);
    }
    drop(out);
    Zip::start(o)?.run()
}

/// The archive and the choices made so far.
pub(super) struct Zip {
    pub o: Options,
    pub report: Report,
    /// The archive to read, and the one to write.
    pub name: Vec<u8>,
    target: Vec<u8>,
    pub archive: Archive,
    existed: bool,
    /// Names of new entries and the files behind them.
    chosen: BTreeMap<Vec<u8>, PathBuf>,
    directories: BTreeSet<(u64, u64)>,
    missing: Vec<Vec<u8>>,
    /// The walk began at a bare dot, which messages leave out.
    here: bool,
    /// -i and -x left out a file that an operand found.
    filtered: bool,
}

/// An archive name without a dot gains .zip.
fn archive_name(mut name: Vec<u8>) -> Vec<u8> {
    let last = name.rsplit(|&b| b == b'/').next().unwrap_or_default();
    if name != b"-" && !last.contains(&b'.') {
        name.extend(b".zip");
    }
    name
}

/// An 8.3 name: the parts of each component around its first dot, without
/// the characters that MS-DOS doesn't allow.
fn dos_name(name: &[u8]) -> Vec<u8> {
    let parts = name.split(|&b| b == b'/').map(|part| {
        let start = part.iter().position(|&b| b != b'.').unwrap_or(part.len());
        let mut fields = part[start..].split(|&b| b == b'.').map(|field| {
            field
                .iter()
                .filter(|b| !b" \"*+,:;<=>?[\\]|".contains(b))
                .map(u8::to_ascii_uppercase)
                .collect::<Vec<u8>>()
        });
        let mut name: Vec<u8> = fields.next().unwrap_or_default();
        name.truncate(8);
        if let Some(ext) = fields.next() {
            name.push(b'.');
            name.extend(ext.iter().take(3));
        }
        name
    });
    parts.collect::<Vec<_>>().join(&b'/')
}

/// The Unicode name in an Info-ZIP path field, §4.6.9, and whether the CRC in
/// it belongs to the entry's name.
fn unicode_field(e: &Member) -> Option<(Vec<u8>, bool)> {
    let mut rest = &e.extra[..];
    while let [a, b, lo, hi, tail @ ..] = rest {
        let len = usize::from(u16::from_le_bytes([*lo, *hi]));
        let value = tail.get(..len)?;
        if [*a, *b] == *b"up" && len > 5 && value[0] == 1 {
            let crc = u32::from_le_bytes([value[1], value[2], value[3], value[4]]);
            return Some((value[5..].to_vec(), crc == bu_crc::crc32(0, &e.name)));
        }
        rest = &tail[len..];
    }
    None
}
/// §4.4.4 bit 11: the name itself is UTF-8.
const UTF8: u16 = 1 << 11;
fn escaped(name: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for c in String::from_utf8_lossy(name).chars() {
        match u32::from(c) {
            n @ 0..=0x7f => out.push(n as u8),
            n @ 0x80..=0xffff => out.extend(format!("#U{n:04x}").bytes()),
            n => out.extend(format!("#L{n:06x}").bytes()),
        }
    }
    out
}

impl Zip {
    fn start(mut o: Options) -> Result<Self> {
        let stdin_names = o.has("@");
        let mut early = Report::new(&o, true);
        if o.has("sc") {
            let mut text = b"command line:\n'zip'  ".to_vec();
            for arg in o.typed.iter().chain(&o.paths) {
                text.extend([b"'", &arg[..], b"'  "].concat());
            }
            let lines: &[&[u8]] = &[&text, b"\n\nzip error: Interrupted (show command line)\n"];
            return Err(fail(io::stdout(), lines, 9));
        }
        let edits = matches!(
            o.mode,
            Mode::Delete | Mode::Freshen | Mode::Update | Mode::Copy
        );
        if o.paths.is_empty() && !io::stdout().is_terminal() {
            if stdin_names {
                // Without an archive operand the archive is stdout and the data
                // stdin, which the names would also need.
                let reason: &[u8] = b"Invalid command arguments (can't use - and -@ together)";
                return Err(early.fail(&[reason], 16));
            }
            o.paths.push(b"-".to_vec());
            if !edits && !o.has("g") {
                o.paths.push(b"-".to_vec());
            }
        }
        if o.paths.is_empty() {
            return Err(bad("archive name required"));
        }
        let arguments: Vec<_> = o.typed.iter().chain(&o.paths).cloned().collect();
        if stdin_names {
            // The archive is the first operand wherever -@ stands, and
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
            o.paths.splice(1..1, names);
        }
        // A repair works on the file as named, if there is one.
        let repairs = ["A", "J", "F", "FF"].iter().any(|r| o.has(r));
        let name = if repairs && path(&o.paths[0]).exists() {
            o.paths[0].clone()
        } else {
            archive_name(o.paths[0].clone())
        };
        let target = o.out.clone().map_or_else(|| name.clone(), archive_name);
        let mut report = Report::new(&o, target == b"-");
        if name == b"-" && (edits || o.has("g")) {
            let reason: &[u8] =
                b"Invalid command arguments (can't use -d, -f, -u, -U, or -g on stdout\n)";
            return Err(report.fail(&[reason], 16));
        }
        if o.split.is_some_and(|n| n > 0) && target == b"-" {
            let reason: &[u8] =
                b"Invalid command arguments (archive name must end in .zip for splits)";
            return Err(report.fail(&[reason], 16));
        }
        for (option, text) in [
            ("DF", &b"-DF (--diff) requires -O (--out)"[..]),
            ("U", b"-U (--copy) requires -O (--out)"),
        ] {
            if o.has(option) && o.out.is_none() {
                return Err(report.fail(&[b"Invalid command arguments (", text, b")"], 16));
            }
        }
        // Another spelling, or a link, can lead to the same archive.
        let same = name == target || {
            let id = |name: &[u8]| fs::metadata(path(name)).map(|m| (m.dev(), m.ino()));
            id(&name).is_ok_and(|old| id(&target).is_ok_and(|new| new == old))
        };
        if o.out.is_some() && same && name != b"-" && target != b"-" {
            let text: &[u8] =
                b"Invalid command arguments (--out path must be different than in path: ";
            return Err(report.fail(&[text, &name, b")"], 16));
        }
        report.open_log(&o, &arguments)?;
        Ok(Self {
            o,
            report,
            name,
            target,
            archive: Archive::default(),
            existed: false,
            chosen: BTreeMap::new(),
            directories: BTreeSet::new(),
            here: false,
            missing: Vec::new(),
            filtered: false,
        })
    }

    /// The archive isn't one, or is damaged.
    pub(super) fn invalid(&mut self, cause: &io::Error) -> io::Error {
        let lines: &[&[u8]] = if cause.to_string() == directory::MISSING_END {
            &[
                b"missing end signature--probably not a zip file (did you",
                b"remember to use binary mode when you transferred it?)",
                b"(if you are trying to read a damaged archive try -F)",
            ]
        } else {
            &[]
        };
        let text = cause.to_string();
        let own: &[&[u8]] = &[text.as_bytes()];
        for line in if lines.is_empty() { own } else { lines } {
            if let Err(e) = self.report.warn(&[line]) {
                return e;
            }
        }
        self.report
            .fail(&[b"Zip file structure invalid (", &self.name, b")"], 3)
    }

    fn open(&mut self) -> Result<()> {
        let archive = path(&self.name);
        let found = self.name != b"-" && archive.try_exists()?;
        // An option that works on entries alone needs an archive to read.
        let must = self.o.out.is_some() || self.o.lists() && self.o.paths.len() == 1;
        if !found && !must {
            return Ok(());
        }
        let source = match Source::open(archive) {
            Ok(source) => source,
            Err((file, e)) => {
                let file = file.into_os_string().into_vec();
                return Err(self.report.fail_file(&e, NOT_FOUND, &file, 18));
            }
        };
        let splitting = self.o.split.is_some_and(|n| n > 0);
        if self.o.out.is_none() && !self.o.lists() && (splitting || source.volume_size().is_some())
        {
            self.report
                .warn(&[b"cannot update a split archive (use --out option)"])?;
            return Err(self
                .report
                .fail(&[b"Invalid command arguments (", &self.name, b")"], 16));
        }
        // A split archive stays split unless -s says otherwise.
        self.o.split = self.o.split.or(source.volume_size());
        self.archive = Archive::open(source).map_err(|e| self.invalid(&e))?;
        self.existed = true;
        self.unicode()
    }

    /// Compare the Unicode names in the archive with the entries' own names.
    fn unicode(&mut self) -> Result<()> {
        if self.o.unicode == Unicode::No {
            return Ok(());
        }
        for item in &mut self.archive.items {
            let e = &mut item.entry;
            match unicode_field(e) {
                Some((name, true)) if self.o.unicode == Unicode::Utf8 => {
                    e.name = name;
                    e.flags |= UTF8;
                }
                Some((_, false)) if matches!(self.o.unicode, Unicode::Warn | Unicode::Utf8) => {
                    self.report
                        .warn(&[b"Unicode does not match path - ignoring Unicode: ", &e.name])?;
                }
                Some((_, false)) if self.o.unicode == Unicode::Quit => {
                    self.report
                        .warn(&[b"Unicode does not match path:  ", &e.name])?;
                    self.report.say(&[
                        b"                     Likely entry name changed but Unicode not updated\n",
                        b"                     Use -UN=i to ignore errors or n for no Unicode paths\n",
                    ])?;
                    let reason: &[u8] = b"Zip file structure invalid (Unicode path error)";
                    return Err(self.report.fail(&[reason], 3));
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn run(mut self) -> Result<u8> {
        if self.o.has("F") || self.o.has("FF") {
            return self.repair();
        }
        if self.o.has("A") || self.o.has("J") {
            return self.unstub();
        }
        self.open()?;
        let edits = matches!(self.o.mode, Mode::Update | Mode::Freshen | Mode::Delete);
        if (edits || self.o.has("g")) && self.archive.items.is_empty() {
            self.report.warn(&[&self.name, b" not found or empty"])?;
        }
        if self.o.paths.len() == 1 && self.o.filters() && !self.o.has("R") {
            let reason: &[u8] = b"Invalid command arguments (nothing to select from)";
            return Err(self.report.fail(&[reason], 16));
        }
        match self.o.mode {
            Mode::Delete | Mode::Copy => self.select()?,
            _ => self.scan()?,
        }
        self.finish()
    }

    // ---- Entries of the archive, for -d and -U.

    fn select(&mut self) -> Result<()> {
        let verb = if self.o.mode == Mode::Delete {
            for option in ["m", "r", "R", "c"] {
                if self.o.has(option) {
                    self.report
                        .warn(&[b"invalid option(s) used with -d; ignored."])?;
                    break;
                }
            }
            Verb::Delete
        } else {
            Verb::Copy
        };
        let zone = zone();
        let patterns = self.o.paths[1..].to_vec();
        for pattern in patterns {
            let mut found = false;
            for item in &mut self.archive.items {
                let e = &item.entry;
                if !self.o.matches(&pattern, &e.name) {
                    continue;
                }
                found = true;
                let time = e.timestamp(&zone).map_or(0, Timestamp::seconds);
                if self.o.selected(&e.name) && self.o.in_time(time) {
                    item.verb = verb;
                }
            }
            if !found {
                let what: &[u8] = if verb == Verb::Delete {
                    b"name not matched: "
                } else {
                    b"not in archive: "
                };
                self.miss(what, &pattern)?;
            }
        }
        if verb == Verb::Copy && self.o.paths.len() > 1 {
            self.archive.items.retain(|i| i.verb == Verb::Copy);
        }
        Ok(())
    }
    fn miss(&mut self, what: &[u8], name: &[u8]) -> Result<()> {
        self.report.warn(&[what, name])?;
        self.missing.push(name.to_vec());
        if self.o.has("MM") {
            let cause = io::Error::from(io::ErrorKind::NotFound);
            return Err(self.report.fail_file(&cause, NOT_FOUND, name, 18));
        }
        Ok(())
    }

    // ---- Files, for the other modes.

    fn scan(&mut self) -> Result<()> {
        let operands = self.o.paths[1..].to_vec();
        if self.o.has("R") {
            self.here = true;
            self.visit(Path::new("."), &operands, true)?;
        } else if operands.is_empty() && matches!(self.o.mode, Mode::Update | Mode::Freshen) {
            self.named(None)?;
        } else {
            for name in operands {
                self.operand(&name)?;
            }
        }
        if self.o.mode == Mode::Sync && !self.chosen.is_empty() {
            for item in &mut self.archive.items {
                if !self.chosen.contains_key(&item.entry.name) {
                    item.verb = Verb::Delete;
                }
            }
        }
        if self.o.has("DF") {
            self.archive.items.retain(Item::is_new);
        }
        Ok(())
    }
    fn operand(&mut self, name: &[u8]) -> Result<()> {
        let p = path(name);
        self.here = name == b".";
        if name == b"-" {
            return self.add(p, None, name.to_vec());
        }
        match self.metadata(p) {
            Ok(_) => self.visit(p, &[], self.o.has("r")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // The name can still be a pattern for entries.
                if !self.named(Some(name))? {
                    self.miss(b"name not matched: ", name)?;
                }
                Ok(())
            }
            Err(e) => Err(self.report.fail_file(&e, NOT_FOUND, name, 18)),
        }
    }
    fn metadata(&self, p: &Path) -> Result<fs::Metadata> {
        if self.o.has("y") {
            fs::symlink_metadata(p)
        } else {
            fs::metadata(p)
        }
    }
    /// Add the files whose entries match, or those of every entry, and tell
    /// whether there is such an entry.
    fn named(&mut self, pattern: Option<&[u8]>) -> Result<bool> {
        let names: Vec<_> = self
            .archive
            .items
            .iter()
            .map(|i| i.entry.name.clone())
            .filter(|n| pattern.is_none_or(|p| self.o.matches(p, n)))
            .collect();
        for name in &names {
            let p = path(name.strip_suffix(b"/").unwrap_or(name));
            if self.metadata(p).is_ok() {
                self.visit(p, &[], false)?;
            }
        }
        Ok(!names.is_empty())
    }
    /// Add one file, or with `recurse` all that a directory holds. With -R,
    /// `patterns` select the names, matching any trailing part of a path.
    fn visit(&mut self, p: &Path, patterns: &[Vec<u8>], recurse: bool) -> Result<()> {
        let meta = match self.metadata(p) {
            Ok(meta) => meta,
            // A dangling link, or a file that has gone since its directory was read.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let name = p.as_os_str().as_bytes();
                return self.miss(
                    b"name not matched: ",
                    name.strip_prefix(b"./")
                        .filter(|_| self.here)
                        .unwrap_or(name),
                );
            }
            Err(e) => {
                return Err(self
                    .report
                    .fail_file(&e, NOT_FOUND, p.as_os_str().as_bytes(), 18))
            }
        };
        let dir = meta.is_dir();
        if dir && !self.directories.insert((meta.dev(), meta.ino())) {
            return Ok(());
        }
        // The archive can stand in a directory that goes into it. So can a link
        // to it, which -y sees as a file of its own, and which the new archive
        // replaces.
        let replaced = || {
            self.o.out.is_none()
                && fs::symlink_metadata(path(&self.target))
                    .is_ok_and(|m| (m.dev(), m.ino()) == (meta.dev(), meta.ino()))
        };
        if self
            .archive
            .source
            .as_ref()
            .is_some_and(|s| s.is(&meta) || replaced())
            || !dir && p == path(&self.target)
        {
            return Ok(());
        }
        let mut name = p.as_os_str().as_bytes();
        while let Some(rest) = name.strip_prefix(b"./").or(name.strip_prefix(b"/")) {
            name = rest;
        }
        let mut name = name.to_vec();
        if dir && !name.ends_with(b"/") {
            name.push(b'/');
        }
        let wanted = !self.o.has("R")
            || patterns.iter().any(|pattern| {
                let tails = (0..=name.len()).filter(|&i| i == 0 || name[i - 1] == b'/');
                tails
                    .map(|i| &name[i..])
                    .any(|tail| match self.o.has("nw") {
                        true => pattern == tail,
                        false => options::matches_within(pattern, tail),
                    })
            });
        let top = name == b"./" || name == b"/";
        let special = !dir && !meta.is_file() && !meta.is_symlink();
        if wanted && !top && !(dir && self.o.has("D")) && self.allowed(special, &meta, p)? {
            self.add(p, Some(&meta), name)?;
        }
        if dir && recurse {
            let mut names = fs::read_dir(p)
                .and_then(|entries| {
                    entries
                        .map(|e| e.map(|e| e.file_name()))
                        .collect::<Result<Vec<_>>>()
                })
                .map_err(|e| {
                    self.report
                        .fail_file(&e, NOT_FOUND, p.as_os_str().as_bytes(), 18)
                })?;
            names.sort();
            for name in names {
                self.visit(&p.join(name), patterns, true)?;
            }
        }
        Ok(())
    }
    /// Whether to read this kind of file: -FI turns named pipes on.
    fn allowed(&mut self, special: bool, meta: &fs::Metadata, p: &Path) -> Result<bool> {
        if !special {
            return Ok(true);
        }
        let name = p.as_os_str().as_bytes();
        let pipe = meta.mode() & TYPE == crate::FIFO;
        if pipe && self.o.has("FI") {
            self.report.warn(&[b"Reading FIFO (Named Pipe): ", name])?;
            return Ok(true);
        }
        let text: &[u8] = if pipe {
            b"ignoring FIFO (Named Pipe) - use -FI to read: "
        } else {
            b"ignoring special file: "
        };
        self.report.warn(&[text, name])?;
        Ok(false)
    }

    /// Decide about one file whose name in the archive would be `name`.
    fn add(&mut self, p: &Path, meta: Option<&fs::Metadata>, mut name: Vec<u8>) -> Result<()> {
        let dir = meta.is_some_and(fs::Metadata::is_dir);
        let time = meta.map_or(0, MetadataExt::mtime);
        if meta.is_some() && !self.o.in_time(time) {
            return Ok(());
        }
        if !self.o.selected(&name) {
            self.filtered = true;
            return Ok(());
        }
        if self.o.has("j") {
            if dir {
                return Ok(());
            }
            name = name.rsplit(|&b| b == b'/').next().unwrap_or(&name).to_vec();
        }
        if self.o.has("k") {
            name = dos_name(&name);
        }
        if let Some(other) = self.chosen.get(&name) {
            if other == p {
                return Ok(());
            }
            let mut names = [other.as_os_str().as_bytes(), p.as_os_str().as_bytes()];
            names.sort_unstable();
            let mut text = [
                b"\tzip warning:   first full name: ",
                names[0],
                b"\n                      second full name: ",
                names[1],
                b"\n                     name in zip file repeated: ",
                &name,
                b"\n",
            ]
            .concat();
            if self.o.has("j") {
                text.extend(b"                     this may be a result of using -j\n");
            }
            self.report.say(&[&text])?;
            let reason: &[u8] = b"Invalid command arguments (cannot repeat names in zip file)";
            return Err(self.report.fail(&[reason], 16));
        }
        self.chosen.insert(name.clone(), p.to_owned());
        if self.o.has("MM") && meta.is_some_and(fs::Metadata::is_file) {
            if let Err(e) = File::open(p) {
                let file = p.as_os_str().as_bytes();
                return Err(self.report.fail_file(&e, NOT_FOUND, file, 18));
            }
        }
        let length = meta.filter(|m| m.is_file()).map_or(0, fs::Metadata::len);
        let index = self.archive.items.iter().position(|i| i.entry.name == name);
        let verb = match index {
            Some(i) => {
                let item = &mut self.archive.items[i];
                item.picked = true;
                let e = &item.entry;
                // A DOS time counts pairs of seconds.
                let step = if e.modified.is_some() { 1 } else { 2 };
                let age = |t: i64| t.div_euclid(step);
                let old = e.timestamp(&zone()).map(Timestamp::seconds);
                let newer = old.is_none_or(|t| age(time) > age(t));
                let changed = old.is_none_or(|t| age(time) != age(t)) || length != e.size;
                let take = match self.o.mode {
                    Mode::Update | Mode::Freshen => newer,
                    Mode::Sync => changed,
                    _ => !self.o.has("DF") || changed,
                };
                if !take {
                    return Ok(());
                }
                if self.o.mode == Mode::Freshen {
                    Verb::Freshen
                } else {
                    Verb::Update
                }
            }
            None if self.o.mode == Mode::Freshen => return Ok(()),
            None => Verb::Add,
        };
        let input = match meta {
            None => Input::Stdin,
            Some(m) if m.is_symlink() => {
                Input::Bytes(fs::read_link(p)?.into_os_string().into_vec())
            }
            Some(_) if dir => Input::Bytes(Vec::new()),
            Some(_) => Input::File(p.to_owned()),
        };
        let mode = meta.map_or(FILE | 0o600, MetadataExt::mode);
        let (method, level) = self.o.compression(&name);
        let mut item = Item::new(name, input, mode, time, level)?;
        item.set_method(method);
        item.verb = verb;
        item.length = length;
        if let Some(m) = meta {
            item.path = Some(p.to_owned());
            item.read = Some(m.clone());
            if m.is_symlink() {
                item.length = m.len();
            } else if !dir {
                item.ends = self.o.ends;
            }
            if !self.o.has("X") {
                item.owner_and_times(m);
            }
        }
        if self.o.has("k") {
            // §4.4.2: version 2.0 of MS-DOS, which knows no Unix modes.
            item.entry.creator = 20;
            item.entry.external = if dir { 0x10 } else { 0 };
        }
        match index {
            Some(i) => {
                item.entry.comment = self.archive.items[i].entry.comment.clone();
                let old = std::mem::replace(&mut self.archive.items[i], item);
                self.archive.items[i].old = Some(Box::new(old));
            }
            None => self.archive.items.push(item),
        }
        Ok(())
    }

    // ---- The result.

    fn list(&mut self) -> Result<u8> {
        let edits = self.archive.items.iter().any(|i| i.verb != Verb::Keep);
        let all = self.o.paths.len() == 1 && !edits;
        let head: &[u8] = match self.o.mode {
            _ if all => b"Archive contains:\n",
            Mode::Delete => b"Would Delete:\n",
            Mode::Copy => b"Would Copy:\n",
            _ => b"Would Add/Update:\n",
        };
        let names = !self.o.has("total") && !self.report.quiet;
        if self.o.has("total") && self.report.quiet {
            return Ok(0);
        }
        let (mut count, mut size) = (0u64, 0);
        if names {
            self.report.show(&[head])?;
        }
        let sync = self.o.mode == Mode::Sync;
        for item in &self.archive.items {
            if !all && (item.verb == Verb::Keep || sync && item.verb == Verb::Delete) {
                continue;
            }
            count += 1;
            size += item.input_size();
            if !names {
                continue;
            }
            let e = &item.entry;
            let unicode = if e.flags & UTF8 != 0 {
                Some(escaped(&e.name))
            } else {
                unicode_field(e)
                    .filter(|f| f.1 && self.o.unicode != Unicode::No)
                    .map(|f| escaped(&f.0))
            };
            let plain = match &unicode {
                Some(name) if e.flags & UTF8 != 0 || self.o.has("sU") => name,
                _ => &e.name,
            };
            self.report.show(&[b"  ", plain, b"\n"])?;
            if let Some(name) = unicode.filter(|_| self.o.has("su")) {
                self.report
                    .show(&[b"     Escaped Unicode:  ", &name, b"\n"])?;
            }
        }
        let text = format!("Total {count} entries ({size} bytes)\n");
        self.report.show(&[text.as_bytes()])?;
        Ok(0)
    }

    fn nothing(&mut self) -> io::Error {
        let mut hint = Vec::new();
        let loose = self.o.has("r") && self.o.mode != Mode::Delete && !self.o.filters();
        if loose && !self.report.quiet && self.o.paths.len() > 1 {
            hint.extend(b"try: zip");
            for arg in self.o.typed.iter().chain(&self.o.paths[..1]) {
                hint.extend([b" ", &arg[..]].concat());
            }
            hint.extend(b" . -i");
            for arg in &self.o.paths[1..] {
                hint.extend([b" ", &arg[..]].concat());
            }
        } else {
            hint.extend(&self.name);
        }
        self.report.fail(&[b"Nothing to do! (", &hint, b")"], 12)
    }

    fn finish(mut self) -> Result<u8> {
        if self.o.lists() {
            return self.list();
        }
        let changes = self.archive.items.iter().any(|i| i.verb != Verb::Keep);
        let whole = self.o.paths.len() == 1 && self.existed;
        if !changes {
            if self.existed && self.o.out.is_some() && whole {
                for item in &mut self.archive.items {
                    item.verb = Verb::Copy;
                }
            } else if self.o.has("DF") || self.o.has("z") && whole {
            } else if whole && (self.o.has("T") || self.o.has("o") || self.o.has("c")) {
                return self.keep_as_is();
            } else if self.o.has("o") && self.o.paths.len() == 1 {
                return Err(self.absent());
            } else if self.o.mode == Mode::Sync && !self.chosen.is_empty() {
                self.report.say(&[b"Archive is current\n"])?;
                return Ok(0);
            } else if matches!(self.o.mode, Mode::Update | Mode::Freshen) {
                return Ok(12);
            } else if self.filtered && self.archive.items.is_empty() {
                // The operands were found, so an empty archive is the answer.
            } else {
                return Err(self.nothing());
            }
        }
        self.write(true)
    }

    pub(super) fn absent(&mut self) -> io::Error {
        self.report
            .fail(&[b"Missing or empty zip file (", &self.name, b")"], 13)
    }

    /// -T, -o, and -c without anything to add.
    fn keep_as_is(&mut self) -> Result<u8> {
        if self.o.has("T") {
            let archive = path(&self.name).to_owned();
            self.test(&archive, None)?;
        }
        if self.o.has("o") {
            if let Some(time) = self.newest() {
                File::options()
                    .append(true)
                    .open(path(&self.name))?
                    .set_modified(time)?;
            }
        }
        Ok(0)
    }
    fn newest(&self) -> Option<SystemTime> {
        let zone = zone();
        let entries = self.archive.items.iter();
        let newest = entries
            .filter(|i| i.verb != Verb::Delete)
            .filter_map(|i| i.entry.timestamp(&zone))
            .map(Timestamp::seconds)
            .max()?;
        UNIX_EPOCH.checked_add(Duration::from_secs(u64::try_from(newest).ok()?))
    }

    /// Check every entry of the new archive, or hand it to -TT's command.
    fn test(&mut self, archive: &Path, volumes: Option<&Volumes>) -> Result<()> {
        let result = if let Some(command) = self.o.tester.clone() {
            // The file replaces {}, or follows the command.
            let file = archive.as_os_str().as_bytes();
            let mut file = [
                b"'",
                &file
                    .split(|&b| b == b'\'')
                    .collect::<Vec<_>>()
                    .join(&b"'\\''"[..])[..],
                b"'",
            ]
            .concat();
            let line = match command.windows(2).position(|w| w == b"{}") {
                Some(i) => [&command[..i], &file[..], &command[i + 2..]].concat(),
                None => {
                    file.insert(0, b' ');
                    [&command[..], &file[..]].concat()
                }
            };
            let mut shell = Command::new("/bin/sh");
            shell.arg("-c").arg(OsString::from_vec(line));
            if self.target == b"-" {
                shell.stdout(Stdio::null());
            }
            shell.status().is_ok_and(|s| s.success())
        } else {
            let source = match volumes {
                Some(v) => v.source(),
                None => Source::open(archive).map_err(|(_, e)| e),
            };
            match source.and_then(|s| self.verify(s)) {
                Ok(good) => good,
                Err(e) => {
                    self.report.show(&[e.to_string().as_bytes(), b"\n"])?;
                    false
                }
            }
        };
        let name = self.target.clone();
        if !result {
            self.report.show(&[b"test of ", &name, b" FAILED\n"])?;
            return Err(self.report.fail(&[BAD_TEST.as_bytes()], 8));
        }
        self.report.say(&[b"test of ", &name, b" OK\n"])
    }
    fn verify(&mut self, source: Source) -> Result<bool> {
        let mut archive = Archive::open(source)?;
        let verbose = self.report.verbose && !self.report.quiet;
        if verbose {
            self.report
                .say(&[b"Archive:  ", &self.target.clone(), b"\n"])?;
            if !archive.comment.is_empty() {
                let text: Vec<u8> = archive
                    .comment
                    .iter()
                    .copied()
                    .filter(|&b| b != b'\r')
                    .collect();
                self.report.say(&[&text, b"\n"])?;
            }
        }
        let source = archive
            .source
            .as_mut()
            .ok_or_else(|| bad("missing archive"))?;
        let mut good = true;
        for item in &archive.items {
            let e = &item.entry;
            let mut work = Work {
                limit: u64::MAX,
                steps: 0,
            };
            let result = e.decode(source, io::sink(), &mut work);
            let pad = vec![b' '; 22usize.saturating_sub(e.name.len())];
            match result {
                Ok(()) if verbose => {
                    self.report
                        .say(&[b"    testing: ", &e.name, &pad, b"   OK\n"])?;
                }
                Ok(()) => {}
                Err(cause) => {
                    good = false;
                    let cause = format!("  {cause}\n");
                    self.report.show(&[&e.name, &pad, cause.as_bytes()])?;
                }
            }
        }
        if verbose && good {
            let name = self.target.clone();
            self.report
                .say(&[b"No errors detected in compressed data of ", &name, b".\n"])?;
        }
        Ok(good)
    }

    /// Write the archive to a temporary file, test it, and put it in place.
    /// Then delete the files that -m moved.
    pub(super) fn write(mut self, progress: bool) -> Result<u8> {
        let split = self.o.split.filter(|&n| n > 0);
        let target = path(&self.target).to_owned();
        let quiet = Report::new(&self.o, self.target == b"-");
        let report = std::mem::replace(&mut self.report, quiet);
        let mut p = Progress::new(&self.o, report, &self.archive.items);
        if split.is_some() && self.o.has("sv") {
            p.split = Some(target.clone());
            let text = format!("splitsize = {}\n", split.unwrap_or(0));
            p.report.say(&[text.as_bytes()])?;
        }
        if !progress {
            p.ask_archive = false;
        }
        self.archive.progress = Some(p);
        let all: Vec<usize> = (0..self.archive.items.len()).collect();
        let mut status;
        if self.target == b"-" {
            if self.o.has("T") {
                if let Some(p) = &mut self.archive.progress {
                    p.report.warn(&[b"can't use -T on stdout, -T ignored"])?;
                }
            }
            let mut out = io::BufWriter::new(io::stdout().lock());
            status = self.archive.write(Output::Stream(&mut out), &all)?;
            out.flush()?;
            drop(out);
            self.take_report();
        } else {
            let (guard, mut file) = self.temporary(&target)?;
            if let Some(size) = split {
                let mut volumes = Volumes::create(guard.path(), size)?;
                // The scratch file is read back, so it needs its own handle.
                let mut scratch = File::options().read(true).write(true).open(guard.path())?;
                status = self
                    .archive
                    .write(Output::Volumes(&mut volumes, &mut scratch), &all)?;
                self.take_report();
                self.vacant(&volumes.names(&target))?;
                if self.o.has("T") {
                    let staged = match self.o.tester {
                        Some(_) => volumes.stage(&target)?,
                        None => target.clone(),
                    };
                    self.test(&staged, Some(&volumes))?;
                }
                let time = self.newest().filter(|_| self.o.has("o"));
                volumes
                    .keep(&target, time)
                    .map_err(|e| self.report.fail_file(&e, NO_OUTPUT, &self.target, 15))?;
            } else {
                status = self.archive.write(Output::File(&mut file), &all)?;
                self.take_report();
                self.vacant(std::slice::from_ref(&target))?;
                file.sync_all()?;
                if self.o.has("T") {
                    self.test(guard.path(), None)?;
                }
                if let (Some(source), None) = (&self.archive.source, &self.o.out) {
                    file.set_permissions(source.metadata()?.permissions())?;
                }
                if let Some(time) = self.newest().filter(|_| self.o.has("o")) {
                    file.set_modified(time)?;
                }
                drop(file);
                install(guard, &target)?;
            }
        }
        if self.o.has("m") && self.o.mode != Mode::Delete {
            status = status.max(self.remove()?);
        }
        let (entries, bytes) = self.added();
        self.report.close_log(entries, bytes)?;
        Ok(status)
    }
    /// Check the names of the new files before the first one is put in place:
    /// none may belong to an input, even one that is left out, to the archive
    /// that -O keeps, or to a directory.
    fn vacant(&mut self, names: &[PathBuf]) -> Result<()> {
        let mut found = BTreeSet::new();
        for name in names {
            let text = name.as_os_str().as_bytes();
            let old = match fs::symlink_metadata(name) {
                Ok(old) if old.is_dir() => Err(io::ErrorKind::IsADirectory.into()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                old => old,
            };
            let old = old.map_err(|e| self.report.fail_file(&e, NO_OUTPUT, text, 15))?;
            // A link can hold the place of a volume.
            let read = self.archive.source.as_ref().is_some_and(|s| {
                s.holds(&old) || fs::metadata(name).is_ok_and(|leads_to| s.holds(&leads_to))
            });
            if read && self.o.out.is_none() {
                // The new archive holds what this one did, and `visit` leaves
                // this name out of the inputs.
                continue;
            }
            if read {
                let why: &[&[u8]] = &[NO_OUTPUT.as_bytes(), b" (", text, b" is being read)"];
                return Err(self.report.fail(why, 15));
            }
            found.insert((old.dev(), old.ino()));
        }
        let new = self.archive.items.iter().filter(|i| i.is_new());
        let named = match self.o.mode {
            // These name entries.
            Mode::Delete | Mode::Copy => &[],
            _ => &self.o.paths[1..],
        };
        let named = named.iter().map(|name| path(name));
        for input in new.filter_map(|i| i.path.as_deref()).chain(named) {
            let mut ids = [fs::symlink_metadata(input), fs::metadata(input)]
                .into_iter()
                .flatten();
            if ids.any(|m| found.contains(&(m.dev(), m.ino()))) {
                let text = input.as_os_str().as_bytes();
                let why: &[&[u8]] = &[NO_OUTPUT.as_bytes(), b" (", text, b" is also an input)"];
                return Err(self.report.fail(why, 15));
            }
        }
        Ok(())
    }
    /// The report goes with the archive while it is written.
    fn take_report(&mut self) {
        if let Some(p) = &mut self.archive.progress {
            std::mem::swap(&mut self.report, &mut p.report);
        }
    }
    fn added(&self) -> (u64, u64) {
        self.archive.progress.as_ref().map_or((0, 0), |p| p.added)
    }
    fn temporary(&mut self, target: &Path) -> Result<(bu_sys::ScratchFile, File)> {
        let name = format!(".zip-{}", std::process::id());
        // The cleanup would remove an archive with a temporary name, and some
        // file systems take .ZIP for .zip.
        let last = target.file_name().unwrap_or_default().as_bytes();
        if last.to_ascii_lowercase().starts_with(name.as_bytes()) {
            self.take_report();
            let text = target.as_os_str().as_bytes();
            let why: &[&[u8]] = &[
                NO_OUTPUT.as_bytes(),
                b" (",
                text,
                b" is a reserved temporary path)",
            ];
            return Err(self.report.fail(why, 15));
        }
        let temp = match &self.o.temp {
            Some(dir) => dir.join(&name),
            None => target.with_file_name(&name),
        };
        let private = self.archive.source.is_some() && self.o.out.is_none();
        let mode = if private { 0o600 } else { 0o666 };
        bu_sys::ScratchFile::create_with_mode(temp.clone(), mode).map_err(|e| {
            let report = self
                .archive
                .progress
                .as_mut()
                .map_or(&mut self.report, |p| &mut p.report);
            if self.o.temp.is_some() {
                let temp = temp.as_os_str().as_bytes();
                report.fail_file(&e, "Temporary file failure", temp, 10)
            } else {
                let target = target.as_os_str().as_bytes();
                report.fail_file(&e, NO_OUTPUT, target, 15)
            }
        })
    }
    /// Delete the files behind the new entries, and the directories that
    /// this leaves empty.
    fn remove(&mut self) -> Result<u8> {
        let mut status = 0;
        for item in self.archive.items.iter().rev() {
            let Some(p) = item.path.as_deref().filter(|_| item.is_new()) else {
                continue;
            };
            let result = if item.entry.kind == DIR {
                match fs::remove_dir(p) {
                    Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(()),
                    other => other,
                }
            } else if self
                .metadata(p)
                .is_ok_and(|now| item.read.as_ref().is_none_or(|read| changed(read, &now)))
            {
                // A log can have been rotated or extended since it was read.
                Err(io::Error::other("changed after it was read"))
            } else {
                // This can also be a link whose file is gone by now.
                fs::remove_file(p)
            };
            if let Err(e) = result {
                let cause = bu_diag::file_error(&e);
                let name = p.as_os_str().as_bytes();
                self.report
                    .warn(&[b"could not delete ", name, b": ", cause.as_bytes()])?;
                status = 18;
            }
        }
        Ok(status)
    }
}

/// Whether the file read is no longer the one found, or has other data.
fn changed(read: &fs::Metadata, now: &fs::Metadata) -> bool {
    let id = |m: &fs::Metadata| (m.dev(), m.ino());
    let data = |m: &fs::Metadata| (m.len(), m.mtime(), m.mtime_nsec());
    id(read) != id(now) || read.is_file() && data(read) != data(now)
}

/// Put a finished file in place, also from another file system.
pub(super) fn install(guard: bu_sys::ScratchFile, target: &Path) -> Result<()> {
    let Err(e) = fs::rename(guard.path(), target) else {
        return Ok(());
    };
    if e.kind() != io::ErrorKind::CrossesDevices {
        return Err(e);
    }
    let near = target.with_file_name(format!(".zip-{}", std::process::id()));
    let mut from = File::open(guard.path())?;
    let meta = from.metadata()?;
    let (copy, mut to) = bu_sys::ScratchFile::create(near)?;
    io::copy(&mut from, &mut to)?;
    to.set_permissions(meta.permissions())?;
    to.set_modified(meta.modified()?)?;
    to.sync_all()?;
    fs::rename(copy.path(), target)
}
