//! The source lines of --line-numbers and --source.
use crate::{names::Labels, View};
use bu_elf::cli::*;
use std::{
    collections::HashMap,
    ffi::OsStr,
    fs,
    io::Write,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// How many lines come before the first one of a function or a file.
const CONTEXT: u64 = 5;

/// A source file, and the last line of it that has been shown.
struct File {
    lines: Vec<Vec<u8>>,
    shown: u64,
}

/// Where the last address came from.
#[derive(Default, PartialEq, Clone)]
struct Position {
    file: Vec<u8>,
    function: Vec<u8>,
    line: u64,
    discriminator: u64,
}

pub struct Source<'a> {
    debug: bu_dwarf::Debug<'a>,
    numbers: bool,
    inlines: bool,
    /// What goes before each source line, if source lines are wanted.
    comment: Option<Vec<u8>>,
    from_start: bool,
    prefix: Option<&'a [u8]>,
    strip: usize,
    include: Vec<&'a OsStr>,
    /// When the object was written.
    age: Option<SystemTime>,
    files: HashMap<Vec<u8>, Option<File>>,
    last: Position,
}

impl<'a> Source<'a> {
    /// `debug` keeps the sections of an unlinked object apart by `Elf::spread`.
    pub fn new(a: &Args<'a>, debug: bu_dwarf::Debug<'a>, age: Option<SystemTime>) -> Result<Self> {
        let strip = match a.get("prefix-strip") {
            Some(n) if n.starts_with(b"-") => return Err(bad("prefix strip must be non-negative")),
            Some(n) => bu_elf::debug::number(n) as usize,
            None => 0,
        };
        let comment = a.0.options.iter().rfind(|o| o.name == "source-comment");
        Ok(Self {
            debug,
            numbers: a.has("line-numbers"),
            inlines: a.has("inlines"),
            comment: match comment {
                Some(o) => Some(o.value.map_or(b"# ".to_vec(), |v| v.as_bytes().to_vec())),
                None => a.has("source").then(Vec::new),
            },
            from_start: a.has("file-start-context"),
            prefix: a.get("prefix").filter(|p| !p.is_empty()),
            strip,
            include: a
                .0
                .options
                .iter()
                .filter(|o| o.name == "include")
                .filter_map(|o| o.value)
                .collect(),
            age,
            files: HashMap::new(),
            last: Position::default(),
        })
    }

    /// Say where the code at an address comes from, if that changed.
    pub fn show(
        &mut self,
        v: &View,
        labels: &Labels,
        section: usize,
        address: u64,
        w: &mut dyn Write,
    ) -> Result {
        let place = v.e.spread(section).wrapping_add(address);
        let frames = self.debug.frames(place.wrapping_sub(v.adjust));
        let mut now = Position::default();
        if let Some(f) = frames.first() {
            now = Position {
                file: f.file.clone(),
                function: f.function.to_vec(),
                line: f.line,
                discriminator: f.discriminator,
            };
        }
        if now.function.is_empty() {
            if let Some(l) = labels.function(address, section) {
                now.function = l.name.clone()
            }
        }
        // A variable has no code, but it has a declaration.
        let variable = || self.debug.declaration(place.wrapping_sub(v.adjust), false);
        if let Some((file, line)) = Some(())
            .filter(|_| frames.is_empty())
            .and_then(|()| variable())
        {
            (now.file, now.line) = (file, line)
        }
        if self.numbers {
            let moved = now.function != self.last.function;
            if moved && !now.function.is_empty() {
                w.write_all(&v.names.show(&now.function))?;
                writeln!(w, "():")?;
            }
            let line = (now.line, now.discriminator) != (self.last.line, self.last.discriminator);
            if now.line > 0 && (moved || line) {
                w.write_all(&now.file)?;
                write!(w, ":{}", now.line)?;
                if now.discriminator > 0 {
                    write!(w, " (discriminator {})", now.discriminator)?
                }
                writeln!(w)?;
                for f in frames.iter().skip(1).filter(|_| self.inlines) {
                    write!(w, "inlined by ")?;
                    w.write_all(&f.file)?;
                    write!(w, ":{} (", f.line)?;
                    w.write_all(&v.names.show(f.function))?;
                    writeln!(w, ")")?;
                }
            }
        }
        if now.line > 0 && (now.line, &now.file) != (self.last.line, &self.last.file) {
            self.quote(&now, w)?
        }
        self.last = now;
        Ok(())
    }

    /// The part of the source up to a line that has not been shown yet.
    fn quote(&mut self, now: &Position, w: &mut dyn Write) -> Result {
        let Some(comment) = self.comment.clone() else {
            return Ok(());
        };
        if !self.files.contains_key(&now.file) {
            let file = self.open(&now.file, w)?;
            self.files.insert(now.file.clone(), file);
        }
        let from_start = self.from_start;
        let Some(Some(file)) = self.files.get_mut(&now.file) else {
            return Ok(());
        };
        let context = now.line.saturating_sub(CONTEXT);
        let first = match file.shown {
            0 if from_start => 1,
            0 => context,
            shown if now.line > shown => context.max(shown + 1),
            _ => now.line,
        };
        for n in first.max(1)..=now.line {
            let Some(text) = file.lines.get(n as usize - 1) else {
                break;
            };
            w.write_all(&comment)?;
            w.write_all(text)?;
            writeln!(w)?;
        }
        file.shown = file.shown.max(now.line);
        Ok(())
    }

    fn open(&self, name: &[u8], w: &mut dyn Write) -> Result<Option<File>> {
        let path = Path::new(OsStr::from_bytes(name));
        let mut tried = vec![self.moved(path)];
        if let Some(base) = path.file_name() {
            tried.extend(self.include.iter().map(|dir| Path::new(dir).join(base)))
        }
        let Some((path, bytes)) = tried
            .into_iter()
            .find_map(|p| Some((fs::read(&p).ok()?, p)))
            .map(|(bytes, p)| (p, bytes))
        else {
            return Ok(None);
        };
        let age = fs::metadata(&path).and_then(|m| m.modified()).ok();
        if age
            .zip(self.age)
            .is_some_and(|(source, object)| source > object)
        {
            let text = format!(
                "source file {} is more recent than object file",
                path.display()
            );
            bu_elf::debug::warn("objdump", w, text)?;
        }
        let mut lines: Vec<Vec<u8>> = bytes.split(|b| *b == b'\n').map(<[u8]>::to_vec).collect();
        if lines.last().is_some_and(Vec::is_empty) {
            lines.pop();
        }
        Ok(Some(File { lines, shown: 0 }))
    }

    /// An absolute path below --prefix, without the directories that --prefix-strip
    /// removes from its front.
    fn moved(&self, path: &Path) -> PathBuf {
        let Some(prefix) = self.prefix.filter(|_| path.is_absolute()) else {
            return path.to_path_buf();
        };
        let parts: Vec<_> = path.components().skip(1).collect();
        let strip = self.strip.min(parts.len().saturating_sub(1));
        let mut out = Path::new(OsStr::from_bytes(prefix)).to_path_buf();
        out.extend(&parts[strip..]);
        out
    }
}
