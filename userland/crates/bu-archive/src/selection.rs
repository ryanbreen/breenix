//! GNU tar 1.35, chapter 6, Choosing Files and Names for tar.
//! Keep matching options with each pattern. Creation also snapshots the
//! lengths of the exclusion lists, so later options cannot affect earlier roots.
use super::*;
use bu_bytes::ByteSlice;
use std::{fs, os::unix::fs::MetadataExt, path::PathBuf, rc::Rc};

#[derive(Clone, Copy, Default)]
struct Flags {
    wild: Option<bool>,
    anchored: Option<bool>,
    fold: bool,
    component_only: bool,
    shallow: bool,
}

struct Pattern {
    text: Vec<u8>,
    flags: Flags,
}

pub struct Operand {
    pub base: Rc<PathBuf>,
    pattern: Pattern,
    excludes: usize,
    tags: usize,
    ignores: usize,
}

impl Operand {
    pub fn name(&self) -> &[u8] {
        &self.pattern.text
    }

    pub(super) fn ignore_sources<'a>(&self, s: &'a Selection) -> &'a [ignore::Source] {
        &s.ignores[..self.ignores]
    }

    pub fn recursive(&self) -> bool {
        !self.pattern.flags.shallow
    }

    pub fn excluded(&self, s: &Selection, name: &[u8]) -> bool {
        s.exclude[..self.excludes]
            .iter()
            .any(|p| p.matches(name, true))
    }

    pub(super) fn marker<'a>(&self, s: &'a Selection, dir: &Path) -> Option<&'a Tag> {
        s.tags[..self.tags]
            .iter()
            .rev()
            .find(|tag| tag.present(dir))
    }
}

fn trim_dir(mut name: &[u8]) -> &[u8] {
    while name.len() > 1 && name.ends_with(b"/") {
        name = &name[..name.len() - 1];
    }
    name
}

impl Pattern {
    fn matches(&self, name: &[u8], exclude: bool) -> bool {
        let mut name = trim_dir(name);
        let text = if exclude {
            &self.text[..]
        } else {
            trim_dir(&self.text)
        };
        let flags = self.flags;
        let anchored = flags.anchored.unwrap_or(!exclude);
        let wild = flags.wild.unwrap_or(exclude) && text.iter().any(|b| b"*?[\\".contains(b));
        if wild && !flags.component_only {
            // Stars span slashes. Match the optional leading directories and
            // descendants directly to avoid nested scans of path components.
            let matches = |p: &[u8]| {
                bu_walk::matches_bytes(p, name, flags.fold)
                    || (!anchored
                        && !p.starts_with(b"*")
                        && bu_walk::matches_bytes(&[b"*/", p].concat(), name, flags.fold))
            };
            if matches(text) {
                return true;
            }
            // Appending a slash must not complete a dangling escape.
            let escapes = text.iter().rev().take_while(|&&b| b == b'\\').count();
            return !flags.shallow
                && name.contains(&b'/')
                && escapes.is_multiple_of(2)
                && matches(&[text, b"/*"].concat());
        }
        loop {
            if self.at_start(text, name, wild) {
                return true;
            }
            if anchored {
                return false;
            }
            let Some(i) = name.iter().position(|&b| b == b'/') else {
                return false;
            };
            name = &name[i + 1..];
        }
    }

    fn at_start(&self, text: &[u8], name: &[u8], wild: bool) -> bool {
        let flags = self.flags;
        if !wild {
            let rest = if flags.fold {
                let mut rest = name;
                for a in text.units() {
                    let Some(b) = rest.units().next() else {
                        return false;
                    };
                    if !a.equal(b, |x, y| x.to_lowercase().eq(y.to_lowercase())) {
                        return false;
                    }
                    rest = &rest[b.width()..];
                }
                rest
            } else if let Some(rest) = name.strip_prefix(text) {
                rest
            } else {
                return false;
            };
            return rest.is_empty() || (!flags.shallow && rest.starts_with(b"/"));
        }
        match_components(text, name, flags.fold, flags.shallow)
    }
}

pub(super) fn match_components(text: &[u8], name: &[u8], fold: bool, exact: bool) -> bool {
    let mut components = name.split(|&b| b == b'/');
    for p in text.split(|&b| b == b'/') {
        if !components
            .next()
            .is_some_and(|c| bu_walk::matches_bytes(p, c, fold))
        {
            return false;
        }
    }
    !exact || components.next().is_none()
}

// GNU tar 1.35 section 6.4. The walk capture confirms .hgtags.
const VCS: &[&[u8]] = &[
    b"CVS",
    b"RCS",
    b"SCCS",
    b".git",
    b".gitignore",
    b".gitmodules",
    b".gitattributes",
    b".cvsignore",
    b".svn",
    b".arch-ids",
    b"{arch}",
    b"=RELEASE-ID",
    b"=meta-update",
    b"=update",
    b".bzr",
    b".bzrignore",
    b".bzrtags",
    b".hg",
    b".hgignore",
    b".hgtags",
    b"_darcs",
];

#[derive(PartialEq)]
pub enum Keep {
    Marker,
    Directory,
    Nothing,
}

pub struct Tag {
    name: Option<Vec<u8>>,
    pub keep: Keep,
}

impl Tag {
    fn new(key: &[u8], name: Option<Vec<u8>>) -> Self {
        let keep = if key.ends_with(b"-all") {
            Keep::Nothing
        } else if key.ends_with(b"-under") {
            Keep::Directory
        } else {
            Keep::Marker
        };
        Self { name, keep }
    }

    pub fn name(&self) -> &[u8] {
        self.name.as_deref().unwrap_or(b"CACHEDIR.TAG")
    }

    pub fn report(&self, prefix: &[u8]) -> Result<()> {
        let skipped: &[u8] = if self.keep == Keep::Nothing {
            b"directory"
        } else {
            b"contents"
        };
        io::stderr().write_all(
            &[
                b"tar: ",
                prefix,
                b": contains a cache directory tag ",
                self.name(),
                b"; ",
                skipped,
                b" not dumped\n",
            ]
            .concat(),
        )
    }

    fn present(&self, dir: &Path) -> bool {
        let file = dir.join(path(self.name()));
        let Ok(meta) = fs::symlink_metadata(&file) else {
            return false;
        };
        if self.name.is_some() {
            return true;
        }
        // tar(1), --exclude-caches. Check the regular file's signature prefix.
        const SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";
        let mut prefix = [0; SIGNATURE.len()];
        meta.is_file()
            && fs::File::open(file)
                .and_then(|mut f| f.read_exact(&mut prefix))
                .is_ok()
            && prefix == SIGNATURE
    }
}

#[derive(Default)]
pub struct Selection {
    flags: Flags,
    exclude: Vec<Pattern>,
    tags: Vec<Tag>,
    ignores: Vec<ignore::Source>,
    pub one_fs: bool,
    date: Option<Vec<u8>>,
    mtime_only: bool,
    since: Option<(i64, i64)>,
    unused: Vec<Vec<u8>>,
}

impl Selection {
    pub fn operand(&mut self, base: Rc<PathBuf>, text: Vec<u8>) -> Operand {
        self.unused.clear();
        Operand {
            base,
            pattern: Pattern {
                text,
                flags: self.flags,
            },
            excludes: self.exclude.len(),
            tags: self.tags.len(),
            ignores: self.ignores.len(),
        }
    }

    pub fn add_pattern(&mut self, text: Vec<u8>) {
        self.exclude.push(Pattern {
            text,
            flags: self.flags,
        });
    }

    pub fn exclude(&mut self, text: Vec<u8>) {
        self.unused
            .push(["--exclude ‘".as_bytes(), &text, "’".as_bytes()].concat());
        self.add_pattern(text);
    }

    pub(super) fn tag(&mut self, key: &[u8], name: Vec<u8>) -> Result<()> {
        if matches!(&name[..], b"" | b"." | b"..") || name.contains(&b'/') {
            return Err(bad("expected a tag file name"));
        }
        self.unused
            .push([b"--", key, " ‘".as_bytes(), &name, "’".as_bytes()].concat());
        self.tags.push(Tag::new(key, Some(name)));
        Ok(())
    }

    pub fn ignore(&mut self, key: &[u8], file: Vec<u8>) -> Result<()> {
        if matches!(&file[..], b"" | b"." | b"..") || file.contains(&b'/') {
            return Err(bad("expected an ignore file name"));
        }
        self.unused
            .push([b"--", key, " ‘".as_bytes(), &file, "’".as_bytes()].concat());
        self.ignores.push(ignore::Source::File(file));
        Ok(())
    }

    pub fn flag(&mut self, key: &[u8]) -> bool {
        let flags = &mut self.flags;
        match key {
            b"wildcards" => flags.wild = Some(true),
            b"no-wildcards" => flags.wild = Some(false),
            b"anchored" => flags.anchored = Some(true),
            b"no-anchored" => flags.anchored = Some(false),
            b"ignore-case" => flags.fold = true,
            b"no-ignore-case" => flags.fold = false,
            b"wildcards-match-slash" => flags.component_only = false,
            b"no-wildcards-match-slash" => flags.component_only = true,
            b"recursion" => flags.shallow = false,
            b"no-recursion" => flags.shallow = true,
            b"exclude-vcs-ignores" => self.ignores.push(ignore::Source::Vcs),
            b"exclude-vcs" => {
                for name in VCS {
                    self.add_pattern(name.to_vec())
                }
            }
            b"exclude-backups" => {
                // Built-in backup globs use the exclusion defaults even
                // after --anchored --no-wildcards-match-slash.
                for pattern in [b"*~".as_slice(), b"#*#", b".#*"] {
                    self.exclude.push(Pattern {
                        text: pattern.to_vec(),
                        flags: Flags::default(),
                    });
                }
            }
            b"exclude-caches" | b"exclude-caches-all" | b"exclude-caches-under" => {
                self.tags.push(Tag::new(key, None))
            }
            _ => return false,
        }
        self.unused.push([b"--", key].concat());
        true
    }

    pub fn list_option(&mut self, option: &[u8]) -> Result<()> {
        if let Some(p) = option.strip_prefix(b"exclude=") {
            self.exclude(p.to_vec());
        } else if let Some(i) = option.iter().position(|&b| b == b'=') {
            let key = &option[..i];
            if matches!(key, b"exclude-ignore" | b"exclude-ignore-recursive") {
                return self.ignore(key, option[i + 1..].to_vec());
            }
            if !matches!(
                key,
                b"exclude-tag" | b"exclude-tag-under" | b"exclude-tag-all"
            ) {
                return Err(bad("unsupported file list option"));
            }
            self.tag(key, option[i + 1..].to_vec())?;
        } else if !self.flag(option) {
            return Err(bad("unsupported file list option"));
        }
        Ok(())
    }

    // Report misplaced selection options after finishing the archive.
    // The operands preceding them still produce output (late-option).
    pub fn check_position(&self) -> Result<()> {
        if self.unused.is_empty() {
            return Ok(());
        }
        eprintln!("tar: The following options were used after non-option arguments.  These options are positional and affect only arguments that follow them.  Please, rearrange them properly.");
        for option in &self.unused {
            io::stderr().write_all(&[b"tar: ", &option[..], b" has no effect\n"].concat())?;
        }
        Err(bad("Exiting with failure status due to previous errors"))
    }

    pub(super) fn date(&mut self, date: Vec<u8>, mtime_only: bool) -> Result<()> {
        if self.date.replace(date).is_some() {
            return Err(bad("More than one threshold date\nTry 'tar --help' or 'tar --usage' for more information."));
        }
        self.mtime_only = mtime_only;
        Ok(())
    }

    pub fn finish(&mut self, verbose: bool) -> Result<()> {
        let Some(date) = self.date.take() else {
            return Ok(());
        };
        let option = if self.mtime_only {
            "newer-mtime"
        } else {
            "after-date"
        };
        self.since = parse_date(&date, option, verbose)?;
        Ok(())
    }

    pub fn changed(&self, m: &fs::Metadata) -> bool {
        self.since.is_none_or(|limit| {
            (m.mtime(), m.mtime_nsec()) >= limit
                || (!self.mtime_only && (m.ctime(), m.ctime_nsec()) >= limit)
        })
    }

    pub fn excluded_for_compare_or_delete(&self, name: &[u8]) -> bool {
        self.exclude
            .iter()
            .any(|p| bu_walk::matches_path_suffix(std::ffi::OsStr::from_bytes(&p.text), path(name)))
    }
}

// GNU tar 1.35, Multiple Members with the Same Name and Same Order.
// Bound the counter table by the number of requests.
pub(super) struct Requests<'a> {
    opts: &'a Options,
    counts: Vec<u64>,
    current: usize,
    remaining: usize,
    pub matched: bool,
}

impl<'a> Requests<'a> {
    pub fn new(opts: &'a Options) -> Self {
        Self {
            opts,
            counts: vec![0; opts.files.len()],
            current: 0,
            remaining: opts.files.len(),
            matched: false,
        }
    }

    pub fn complete(&self) -> bool {
        self.opts.occurrence != 0 && self.remaining == 0
    }

    pub fn select(&mut self, e: &Entry) -> Result<Option<&'a Path>> {
        let o = self.opts;
        let selected = self.request(e).filter(|_| {
            o.selection.since.is_none_or(|limit| e.mtime >= limit)
                && !o.selection.exclude.iter().any(|p| p.matches(&e.name, true))
        });
        self.matched |= selected.is_some();
        if selected.is_none() && o.omitted && e.kind() == DIR {
            io::stderr().write_all(
                &[
                    b"tar: ",
                    &reporting::named(trim_dir(&e.name))[..],
                    b": Omitting\n",
                ]
                .concat(),
            )?;
        }
        Ok(selected)
    }

    fn request(&mut self, e: &Entry) -> Option<&'a Path> {
        let o = self.opts;
        if o.files.is_empty() {
            return (o.op != tar::DELETE).then_some(o.dir.as_path());
        }
        let mut base = None;
        for i in self.current..o.files.len() {
            let file = &o.files[i];
            let n = &mut self.counts[i];
            if !file.pattern.matches(&e.name, false) {
                if o.ordered {
                    if *n < o.occurrence.max(1) {
                        break;
                    }
                    self.current = i + 1;
                }
                continue;
            }
            // A directory's children belong to its current occurrence.
            // A wildcard, in contrast, counts successive matching names.
            let descendant = file.recursive()
                && file.pattern.flags.wild != Some(true)
                && trim_dir(&e.name)
                    .strip_prefix(trim_dir(file.name()))
                    .is_some_and(|tail| tail.starts_with(b"/"));
            if *n == 0 || !descendant {
                *n += 1;
                if *n == o.occurrence && e.kind() != DIR && !descendant {
                    self.remaining -= 1;
                }
            }
            if o.occurrence == 0 || *n == o.occurrence {
                base.get_or_insert(file.base.as_path());
            }
            if o.ordered || !matches!(o.op, b'd' | tar::DELETE) {
                break;
            }
        }
        base
    }

    pub fn finish(self) -> Result<()> {
        let mut warned = false;
        let mut missing = false;
        for (file, count) in self.opts.files.iter().zip(self.counts) {
            if count >= self.opts.occurrence.max(1) {
                continue;
            }
            missing = true;
            if count != 0 {
                io::stderr().write_all(
                    &[
                        b"tar: ",
                        file.name(),
                        b": Required occurrence not found in archive\n",
                    ]
                    .concat(),
                )?;
                continue;
            }
            if !warned
                && file.pattern.flags.wild.is_none()
                && file.name().iter().any(|c| b"*?[".contains(c))
            {
                eprintln!("tar: Pattern matching characters used in file names\ntar: Use --wildcards to enable pattern matching, or --no-wildcards to suppress this warning");
                warned = true;
            }
            io::stderr()
                .write_all(&[b"tar: ", file.name(), b": Not found in archive\n"].concat())?;
        }
        if missing {
            return Err(bad("Exiting with failure status due to previous errors"));
        }
        Ok(())
    }
}

pub(crate) fn parse_date(date: &[u8], option: &str, verbose: bool) -> Result<Option<(i64, i64)>> {
    use std::time::{SystemTime, UNIX_EPOCH};
    if matches!(date.first(), Some(b'.' | b'/')) {
        let m = fs::metadata(path(date))?;
        return Ok(Some((m.mtime(), m.mtime_nsec())));
    }
    let zone = bu_time::Zone::load(std::env::var("TZ").ok().as_deref())
        .unwrap_or_else(|_| bu_time::Zone::utc());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    let now = bu_time::Timestamp::new(now.as_secs() as i64, now.subsec_nanos())
        .map_err(|_| bad("invalid clock"))?;
    let Some(t) = std::str::from_utf8(date)
        .ok()
        .and_then(|s| zone.parse(s, now).ok())
    else {
        // GNU tar 1.35 invalid-date uses the earliest threshold.
        io::stderr().write_all(
            &[
                "tar: Substituting -9223372036854775807 for unknown date format ‘".as_bytes(),
                date,
                "’\n".as_bytes(),
            ]
            .concat(),
        )?;
        return Ok(None);
    };
    if verbose {
        let mut display = zone
            .format(t, "%Y-%m-%d %H:%M:%S")
            .map_err(|_| bad("invalid date"))?;
        if t.nanoseconds() != 0 {
            display.push_str(format!(".{:09}", t.nanoseconds()).trim_end_matches('0'));
        }
        if date != display.as_bytes() {
            io::stderr().write_all(
                &[
                    b"tar: Option --",
                    option.as_bytes(),
                    b": Treating date '",
                    date,
                    b"' as ",
                    display.as_bytes(),
                    b"\n",
                ]
                .concat(),
            )?;
        }
    }
    Ok(Some((t.seconds(), t.nanoseconds().into())))
}
