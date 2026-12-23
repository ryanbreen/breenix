//! The text of an archive. The script is this package's own design. It uses
//! POSIX sh, sed, mkdir, chmod, touch, wc, rm, and rmdir, with uudecode and a
//! compressor for the files that need them, and md5sum where there is one.
use crate::member::{Form, Member};
use std::{collections::HashSet, mem::take, ops::Range};

/// What an unpacking archive does with a file that exists.
#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub enum Existing {
    #[default]
    Keep,
    Ask,
    Overwrite,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Limit {
    /// Each part unpacks by itself.
    Whole(usize),
    /// A file may continue in the next part.
    Split(usize),
}

#[derive(Default)]
pub struct Style {
    pub vanilla: bool,
    pub existing: Existing,
    pub no_pipes: bool,
    pub no_count: bool,
    pub no_digest: bool,
    pub no_times: bool,
    pub silent: bool,
    pub cut_mark: bool,
    pub name: Option<Vec<u8>>,
    /// Who sends the archive, for the mail headers.
    pub submitter: Option<Vec<u8>>,
}

/// A word for the shell.
fn quoted(word: &[u8]) -> Vec<u8> {
    let mut out = vec![b'\''];
    for &b in word {
        match b {
            b'\'' => out.extend(b"'\\''"),
            _ => out.push(b),
        }
    }
    out.push(b'\'');
    out
}

/// A file's name as an argument that no command takes for an option.
fn path(name: &[u8]) -> Vec<u8> {
    if name.starts_with(b"-") {
        quoted(&[b"./", name].concat())
    } else {
        quoted(name)
    }
}

/// A name for a message or a comment: one line, with nothing that echo or a
/// terminal would act on.
fn shown(name: &[u8]) -> Vec<u8> {
    name.iter()
        .map(|&b| {
            if b.is_ascii_control() || b == b'\\' {
                b'?'
            } else {
                b
            }
        })
        .collect()
}

/// The parts of a script, each a string, bytes, or a vector of them.
macro_rules! put {
    ($out:expr, $($piece:expr),+ $(,)?) => {
        $($out.extend_from_slice($piece.as_ref());)+
    };
}

/// A shell archive, or a numbered part of one, as it fills.
pub struct Archive<'a> {
    style: &'a Style,
    limit: Option<Limit>,
    number: usize,
    contents: Vec<u8>,
    body: Vec<u8>,
    directories: HashSet<Vec<u8>>,
    /// A file that began in a part before.
    continues: Option<Pieces>,
}

/// A file whose pieces wait in a directory until its last part.
#[derive(Clone)]
struct Pieces {
    directory: String,
    /// The part that it begins in.
    first: usize,
}

const TRAILER: &str = "test $shar_bad = no || exit 1\nexit 0\n";

// The files of a split or unpiped member, in a directory that the script makes
// for it: the stored text, what uudecode makes of it, and the next part's number.
const DATA: &str = "data";
const PACKED: &str = "pack";
const PART: &str = "next";

/// The commands that remove that directory.
fn cleanup(directory: &str) -> String {
    format!(
        "rm -f {directory}/{DATA} {directory}/{PACKED} {directory}/{PART} && rmdir {directory}\n"
    )
}

/// A finished script.
pub struct Part {
    pub number: usize,
    pub text: Vec<u8>,
}

pub enum Event {
    /// The file goes into the archive now.
    Saving,
    /// A part is complete. With true, the file goes on in the next.
    Part(Part, bool),
}

/// The commands that unpack a file, and the directories they make.
struct Block {
    text: Vec<u8>,
    directories: Vec<Vec<u8>>,
}

impl<'a> Archive<'a> {
    pub fn new(style: &'a Style, limit: Option<Limit>) -> Self {
        Self {
            style,
            limit,
            number: 1,
            contents: Vec::new(),
            body: Vec::new(),
            directories: HashSet::new(),
            continues: None,
        }
    }

    fn put(&mut self, entry: &[u8], block: Block) {
        self.contents.extend(entry);
        self.body.extend(block.text);
        self.directories.extend(block.directories);
    }

    /// The directory for a member's own files. Its name is not one that
    /// another file is likely to have, and the script stops if one has it.
    fn scratch(&self, member: &Member) -> String {
        format!("shar_{}_{}.tmp", self.number, &member.md5[..12])
    }

    fn pieces(&self, member: &Member) -> Pieces {
        Pieces {
            directory: self.scratch(member),
            first: self.number,
        }
    }

    /// A member's line in the table of contents.
    fn entry(member: &Member) -> Vec<u8> {
        let mut entry = Vec::new();
        let kind = bu_sys::mode_string(0o100000 | member.mode);
        put!(
            entry,
            format!("# {:>8} {kind} ", member.size),
            shown(&member.name),
            "\n"
        );
        entry
    }

    /// Whether a file fits in an empty part, as it is and in pieces.
    fn fits(&self, member: &Member, size: usize) -> (bool, bool) {
        let pieces = self.pieces(member);
        let mut empty = Self::new(self.style, self.limit);
        empty.number = self.number + 1;
        empty.contents = Self::entry(member);
        empty.continues = Some(pieces.clone());
        let fits = |more: usize| empty.size() + more <= size;
        let lines = member.line_count();
        let last = empty.block(member, Some((lines, &pieces.directory)));
        (
            fits(empty.block(member, None).text.len()),
            lines > 0
                && fits(empty.around(member, 0, &pieces) + member.longest_line())
                && fits(last.text.len()),
        )
    }

    /// Whether a file can be added within the split limit.
    pub fn holds(&self, member: &Member) -> bool {
        let Some(Limit::Split(size)) = self.limit else {
            return true;
        };
        let (whole, pieces) = self.fits(member, size);
        whole || pieces
    }

    /// Add a file, telling `event` what happens in order.
    pub fn add<E>(
        &mut self,
        member: &Member,
        mut event: impl FnMut(Event) -> Result<(), E>,
    ) -> Result<(), E> {
        let entry = Self::entry(member);
        let (size, split) = match self.limit {
            None => (usize::MAX, false),
            Some(Limit::Whole(size)) => (size, false),
            Some(Limit::Split(size)) => (size, true),
        };
        let full = |part: &Self, more: usize| part.size() + entry.len() + more > size;
        let block = self.block(member, None);
        if !full(self, block.text.len()) {
            self.put(&entry, block);
            return event(Event::Saving);
        }
        if !split || !self.fits(member, size).1 {
            if !self.body.is_empty() {
                event(Event::Part(self.finish(None), false))?;
            }
            // A new part makes its own directories.
            let block = self.block(member, None);
            self.put(&entry, block);
            return event(Event::Saving);
        }

        let least = self.around(member, 0, &self.pieces(member)) + member.longest_line();
        if full(self, least) && !self.body.is_empty() {
            event(Event::Part(self.finish(None), false))?;
        }
        event(Event::Saving)?;
        let pieces = self.pieces(member);
        let mut from = 0;
        loop {
            if from > 0 {
                let last = self.block(member, Some((from, &pieces.directory)));
                if from == member.line_count() || !full(self, last.text.len()) {
                    self.put(&entry, last);
                    return Ok(());
                }
            }
            let around = self.around(member, from, &pieces);
            let room = size.saturating_sub(self.size() + entry.len() + around);
            let to = member.fit(from, room);
            let text = self.piece(member, from..to, &pieces.directory);
            self.put(
                &entry,
                Block {
                    text,
                    directories: Vec::new(),
                },
            );
            from = to;
            event(Event::Part(self.finish(Some(pieces.clone())), true))?;
        }
    }

    /// The bytes that go around a piece that starts at a line.
    fn around(&self, member: &Member, from: usize, pieces: &Pieces) -> usize {
        self.piece(member, from..from, &pieces.directory).len() + self.onward(pieces).len()
    }

    /// The command that lets the next part go on.
    fn onward(&self, pieces: &Pieces) -> String {
        format!("echo {} > {}/{PART}\n", self.number + 1, pieces.directory)
    }

    fn size(&self) -> usize {
        self.head().len() + self.body.len() + TRAILER.len() + 32
    }

    /// End this part, and start the next.
    pub fn end(&mut self) -> Part {
        self.finish(None)
    }

    fn finish(&mut self, continues: Option<Pieces>) -> Part {
        let mut text = self.head();
        put!(text, take(&mut self.body));
        if let Some(pieces) = &continues {
            put!(text, self.onward(pieces));
        }
        put!(text, TRAILER);
        self.contents.clear();
        self.directories.clear();
        self.continues = continues;
        self.number += 1;
        Part {
            number: self.number - 1,
            text,
        }
    }

    fn head(&self) -> Vec<u8> {
        let style = self.style;
        let mut out = Vec::new();
        let name = style.name.as_deref().unwrap_or_default();
        if let Some(submitter) = &style.submitter {
            // shar(1), --net-headers.
            let part = if name.contains(&b'/') { "" } else { "/part" };
            put!(
                out,
                "Submitted-by: ",
                shown(submitter),
                "\nArchive-name: ",
                shown(name)
            );
            put!(out, format!("{part}{:02}\n\n", self.number));
        }
        if style.cut_mark {
            put!(out, "---- Cut Here and feed the following to sh ----\n\n");
        }
        put!(out, "#!/bin/sh\n# A shell archive, made by ");
        put!(
            out,
            bu_diag::version_line("shar", env!("CARGO_PKG_VERSION")),
            ".\n"
        );
        if !name.is_empty() {
            put!(out, "# Archive name: ", shown(name), "\n");
        }
        if self.limit.is_some() {
            put!(out, format!("# This is part {}.\n", self.number));
        }
        put!(
            out,
            "# To unpack it, delete any lines above '#!/bin/sh', and run 'sh FILE'.\n"
        );
        if style.existing != Existing::Overwrite {
            put!(out, "# To overwrite files that exist, run 'sh FILE -c'.\n");
        }
        put!(out, "#\n#   length mode       name\n", self.contents, "#\n");
        put!(out, "LC_ALL=C\nexport LC_ALL\nshar_bad=no\n");
        put!(
            out,
            "shar_fail() {\n  echo \"shar: $1\" >&2\n  shar_bad=yes\n}\n"
        );
        if style.existing != Existing::Overwrite {
            put!(
                out,
                "shar_over=no\n\
                 test \"X$1\" = X-c && shar_over=yes\n\
                 shar_new() {\n  \
                   test $shar_over = yes && return 0\n  \
                   test -f \"$1\" || test -d \"$1\" || test -h \"$1\" || return 0\n"
            );
            if style.existing == Existing::Ask {
                put!(
                    out,
                    "  if (: < /dev/tty) 2> /dev/null; then\n    \
                       echo \"x - overwrite $2? (y or n)\"\n    \
                       read shar_answer < /dev/tty\n    \
                       case $shar_answer in y* | Y*) return 0 ;; esac\n  \
                     fi\n"
                );
            }
            put!(
                out,
                "  echo \"x - SKIPPING $2 (file already exists)\"\n  return 1\n}\n"
            );
        }
        if !style.vanilla && !style.no_digest {
            put!(
                out,
                "shar_md5=no\n(md5sum < /dev/null) > /dev/null 2>&1 && shar_md5=yes\n"
            );
        }
        let splits = matches!(self.limit, Some(Limit::Split(_)));
        if splits || style.no_pipes && !style.vanilla {
            // mkdir makes a directory that nothing else has, or fails.
            put!(
                out,
                "shar_make() {\n  \
                   mkdir -m 700 $1 && return 0\n  \
                   shar_fail \"cannot make $1 for this archive's own files\"\n  \
                   return 1\n}\n"
            );
        }
        if let Some(Pieces { directory, first }) = &self.continues {
            let next = format!("{directory}/{PART}");
            put!(
                out,
                format!("shar_next={first}\ntest -f {next} && read shar_next < {next}\n"),
                format!("if test \"$shar_next\" != {}; then\n", self.number),
                "  shar_fail \"unpack part $shar_next first\"\n  exit 1\nfi\n"
            );
        }
        out
    }

    /// Lines of a file that later parts go on with.
    fn piece(&self, member: &Member, lines: Range<usize>, directory: &str) -> Vec<u8> {
        let first = lines.start == 0;
        let mut out = Vec::new();
        put!(out, "# ===== ", shown(&member.name), " =====\n");
        if first && !self.style.silent {
            put!(
                out,
                "echo ",
                quoted(&[b"x - reading ", &shown(&member.name)[..]].concat::<u8>()),
                "\n"
            );
        }
        if first {
            put!(out, "shar_make ", directory, " || exit 1\n");
        }
        put!(out, "sed 's/^X//' << ", quoted(&member.delimiter));
        put!(out, if first { " > " } else { " >> " });
        put!(
            out,
            format!("{directory}/{DATA} || shar_fail 'cannot write {directory}/{DATA}'\n")
        );
        put!(
            out,
            member.lines(lines.start, lines.end),
            member.delimiter,
            "\n"
        );
        out
    }

    /// The commands that unpack a file. With `from`, the lines before that
    /// are in a directory already.
    fn block(&self, member: &Member, from: Option<(usize, &str)>) -> Block {
        let style = self.style;
        let file = path(&member.name);
        let name = shown(&member.name);
        let say = |out: &mut Vec<u8>, words: &[u8], rest: &str| {
            if !style.silent {
                let message = [b"x - ", words, b" ", &name[..], rest.as_bytes()].concat();
                put!(out, "  echo ", quoted(&message), "\n");
            }
        };
        let fail = |out: &mut Vec<u8>, reason: &str| {
            let message = [&name[..], b": ", reason.as_bytes()].concat();
            put!(out, " || shar_fail ", quoted(&message), "\n");
        };
        let mut out = Vec::new();
        let mut directories: Vec<Vec<u8>> = Vec::new();
        let rest = from
            .map(|(n, directory)| (n..member.line_count(), directory))
            .filter(|(lines, _)| !lines.is_empty());
        if let Some((lines, directory)) = rest {
            put!(out, self.piece(member, lines, directory));
        } else {
            put!(out, "# ===== ", name, " =====\n");
        }
        let slashes = member
            .name
            .iter()
            .enumerate()
            .skip(1)
            .filter(|(_, &b)| b == b'/');
        for (end, _) in slashes {
            let directory = &member.name[..end];
            if directory.ends_with(b"/") || self.directories.contains(directory) {
                continue;
            }
            directories.push(directory.to_vec());
            let quoted_directory = path(directory);
            put!(
                out,
                "if test ! -d ",
                quoted_directory,
                "; then\n  mkdir ",
                quoted_directory
            );
            if style.silent {
                put!(out, "\n");
            } else {
                let made = [b"x - created directory ", &shown(directory)[..], b"."].concat();
                put!(out, " && echo ", quoted(&made), "\n");
            }
            put!(out, "fi\n");
        }
        let kept = from.is_some();
        let encoded = matches!(member.form, Form::Binary | Form::Packed(_));
        let staged = encoded && (kept || style.no_pipes);
        let directory = from.map_or_else(|| self.scratch(member), |(_, name)| name.to_string());
        let data = format!("{directory}/{DATA}");
        let packed = format!("{directory}/{PACKED}");
        let mut conditions = Vec::new();
        if style.existing != Existing::Overwrite {
            conditions.push([b"shar_new ", &file[..], b" ", &quoted(&name)].concat());
        }
        if staged && !kept {
            conditions.push(format!("shar_make {directory}").into_bytes());
        }
        if conditions.is_empty() {
            conditions.push(b":".to_vec());
        }
        put!(out, "if ", conditions.join(&b" && "[..]), "; then\n");
        let kind = match member.form {
            Form::Empty => " (empty)".to_string(),
            Form::Text => " (text)".to_string(),
            Form::Binary => " (binary)".to_string(),
            Form::Packed(compactor) => format!(" ({})", compactor.stored()),
        };
        say(&mut out, b"extracting", &kind);

        // The command that gives the stored text, and what its here-document
        // needs after the line.
        let (source, document) = if kept {
            (format!("sed -n p < {data}").into_bytes(), Vec::new())
        } else {
            let mut source = b"sed 's/^X//' << ".to_vec();
            source.extend(quoted(&member.delimiter));
            let lines = member.lines(0, member.line_count());
            (source, [lines, &member.delimiter, b"\n"].concat())
        };
        let restore = "not restored";
        match member.form {
            Form::Empty => {
                put!(out, "  sed -n p < /dev/null > ", file);
                fail(&mut out, restore);
            }
            Form::Text => {
                put!(out, "  ", source, " > ", file);
                fail(&mut out, restore);
                put!(out, document);
            }
            _ if staged => {
                if !kept {
                    put!(out, "  ", source, " > ", data);
                    fail(&mut out, restore);
                    put!(out, document);
                }
                if let Form::Packed(compactor) = member.form {
                    put!(out, "  uudecode -o ", packed, " ", data, " &&\n    ");
                    put!(out, compactor.name(), " -dc < ", packed, " > ", file);
                } else {
                    put!(out, "  uudecode -o ", file, " ", data);
                }
                fail(&mut out, restore);
                if !kept {
                    put!(out, "  ", cleanup(&directory));
                }
            }
            Form::Binary => {
                put!(out, "  ", source, " | uudecode -o ", file);
                fail(&mut out, restore);
                put!(out, document);
            }
            Form::Packed(compactor) => {
                put!(out, "  ", source, " | uudecode -o /dev/stdout | ");
                put!(out, compactor.name(), " -dc > ", file);
                fail(&mut out, restore);
                put!(out, document);
            }
        }
        if !style.vanilla {
            if !style.no_times {
                if let Some(time) = touch_time(member.mtime) {
                    put!(out, "  TZ=UTC0 touch -m -t ", time, " ", file);
                    fail(&mut out, "time not restored");
                }
            }
            put!(out, format!("  chmod {:04o} ", member.mode), file);
            fail(&mut out, "mode not restored");
            if !style.no_count {
                // Backquotes would read a backquote in the name as their end.
                put!(
                    out,
                    "  test $(wc -c < ",
                    file,
                    format!(") -eq {}", member.size)
                );
                fail(&mut out, &format!("size is not {} bytes", member.size));
            }
            if !style.no_digest {
                put!(
                    out,
                    "  test $shar_md5 = no ||\n    test \"$(md5sum < ",
                    file
                );
                put!(out, ")\" = '", member.md5, "  -'");
                fail(&mut out, "MD5 check failed");
            }
        }
        put!(out, "fi\n");
        if kept && !style.vanilla {
            put!(out, cleanup(&directory));
        } else if kept && !style.silent {
            // No command that --vanilla-operation allows removes a file.
            put!(out, format!("echo 'x - {directory} is no longer needed'\n"));
        }
        Block {
            text: out,
            directories,
        }
    }
}

/// touch(1)'s form of a time, in UTC. A year past its four digits has none.
fn touch_time(seconds: i64) -> Option<String> {
    let time = bu_time::Timestamp::new(seconds, 0).ok()?;
    let text = bu_time::Zone::utc().format(time, "%Y%m%d%H%M.%S").ok()?;
    (text.len() == "200001020304.05".len()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_one_word_to_the_shell() {
        assert_eq!(quoted(b"a b"), b"'a b'");
        assert_eq!(quoted(b"it's"), b"'it'\\''s'");
        assert_eq!(quoted(b"$(x)`y`\\"), b"'$(x)`y`\\'");
        assert_eq!(path(b"-rf"), b"'./-rf'");
        assert_eq!(shown(b"a\nb\\c\x1b"), b"a?b?c?");
    }

    #[test]
    fn times_are_utc() {
        assert_eq!(touch_time(0).unwrap(), "197001010000.00");
        assert_eq!(touch_time(1_577_934_245).unwrap(), "202001020304.05");
        assert_eq!(touch_time(i64::MAX / 4), None);
    }
}
