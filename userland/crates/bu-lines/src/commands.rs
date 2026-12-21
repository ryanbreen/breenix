use super::{
    address::{number, take},
    buffer::Text,
    command_line, read_line, Editor, Result, ADDRESS, MODIFIED, UNKNOWN, WRITE,
};
use std::{
    ffi::OsStr,
    fs::File,
    io::{BufRead, BufReader, Write},
    os::unix::ffi::OsStrExt,
};

fn suffix(s: &[u8]) -> Result<Option<u8>> {
    match s.trim_ascii() {
        [] => Ok(None),
        [c @ (b'p' | b'l' | b'n' | b'#')] => Ok(Some(*c)),
        _ => Err("Invalid command suffix"),
    }
}
/// The print mode of a line printed both numbered and unambiguously.
pub(crate) const NUMBERED_LIST: u8 = b'L';
/// ed's print suffix, measured against the reference: any run of l, n, and
/// p, with no blanks, combining their effects. `first` is a print command's
/// own letter, which counts as one of the run.
fn ed_suffix(first: Option<u8>, s: &[u8]) -> Result<Option<u8>> {
    let (mut list, mut numbered) = (false, false);
    for &c in first.iter().chain(s) {
        match c {
            b'l' => list = true,
            b'n' => numbered = true,
            b'p' => {}
            _ => return Err("Invalid command suffix"),
        }
    }
    Ok((first.is_some() || !s.is_empty()).then_some(match (list, numbered) {
        (true, true) => NUMBERED_LIST,
        (true, false) => b'l',
        (false, true) => b'n',
        (false, false) => b'p',
    }))
}
fn ex_command(s: &mut &[u8]) -> Result<u8> {
    // Unique short forms for the line commands in POSIX ex.
    let n = s.iter().take_while(|c| c.is_ascii_alphabetic()).count();
    if s.first().is_some_and(u8::is_ascii_uppercase) {
        return Err(UNKNOWN);
    }
    if n <= 1 || s.starts_with(b"k") {
        return take(s).map(|c| match c {
            b'x' => b'X',
            b'n' => b'N',
            b'o' => b'O',
            b'@' => b'M',
            _ => c,
        });
    }
    let cmd = match &s[..n] {
        b"ab" | b"abbr" | b"abbreviate" => b'A',
        b"una" | b"unab" | b"unabbreviate" => b'B',
        b"map" => b'C',
        b"unm" | b"unmap" => b'D',
        b"ar" | b"args" => b'F',
        b"cd" | b"chdir" => b'I',
        b"ne" | b"next" => b'N',
        b"open" | b"op" => b'O',
        b"preserve" | b"pre" => b'P',
        b"recover" | b"rec" => b'T',
        b"rewind" | b"rew" => b'L',
        b"shell" | b"sh" => b'H',
        b"suspend" | b"su" | b"stop" => b'K',
        b"tag" | b"ta" => b'U',
        b"version" | b"ve" => b'J',
        b"append" | b"ap" => b'a',
        b"insert" | b"in" => b'i',
        b"change" | b"ch" => b'c',
        b"delete" | b"del" | b"de" => b'd',
        b"yank" | b"ya" => b'y',
        b"put" | b"pu" => b'x',
        b"print" | b"pr" => b'p',
        b"number" | b"nu" => b'n',
        b"list" | b"li" => b'l',
        b"join" | b"jo" => b'j',
        b"move" | b"mo" => b'm',
        b"copy" | b"co" => b't',
        b"mark" | b"ma" => b'k',
        b"undo" | b"un" => b'u',
        b"redo" | b"red" => b'R',
        b"edit" | b"ed" => b'e',
        b"read" | b"re" => b'r',
        b"file" | b"fi" => b'f',
        b"write" | b"wr" => b'w',
        b"quit" | b"qu" => b'q',
        b"wq" => b'X',
        b"xit" => b'Z',
        b"substitute" | b"sub" => b's',
        b"global" | b"gl" => b'g',
        b"vglobal" => b'v',
        b"set" | b"se" => b'S',
        b"source" | b"so" => b'@',
        b"visual" | b"vi" => b'V',
        _ => return Err(UNKNOWN),
    };
    *s = &s[n..];
    Ok(cmd)
}

// POSIX ex Command Line Parsing. A shell or global command consumes
// the remainder. In a substitution the bars inside either field are data.
fn separator(editor: &Editor, cmd: u8, args: &[u8]) -> Result<Option<usize>> {
    if matches!(cmd, b'!' | b'g' | b'v')
        || matches!(cmd, b'w' | b'r')
            && args.starts_with(b" ")
            && args.trim_ascii_start().starts_with(b"!")
    {
        return Ok(None);
    }
    let mut rest = args;
    if cmd == b's' && !rest.is_empty() {
        let delim = take(&mut rest)?;
        if !editor.pattern_field(&mut rest, delim)?.1
            || !editor.replacement_field(&mut rest, delim)?.1
        {
            return Ok(None);
        }
    }
    while !rest.is_empty() {
        match take(&mut rest)? {
            b'|' => return Ok(Some(args.len() - rest.len() - 1)),
            b'\\' if !rest.is_empty() => {
                take(&mut rest)?;
            }
            _ => {}
        }
    }
    Ok(None)
}

impl Editor {
    /// The print suffix after a command: ed's strict form, or ex's.
    fn print_suffix(&self, s: &[u8]) -> Result<Option<u8>> {
        if self.options.ex {
            suffix(s)
        } else {
            ed_suffix(None, s)
        }
    }
    pub(crate) fn print(
        &mut self,
        lo: usize,
        hi: usize,
        how: u8,
        out: &mut dyn Write,
    ) -> Result<()> {
        self.buffer.check(lo, hi)?;
        for i in lo..=hi {
            self.checkpoint()?;
            let text = &self.buffer.lines[i - 1].text;
            if self.numbered || matches!(how, b'n' | b'#' | NUMBERED_LIST) {
                // Number field observed in the ex number capture.
                if self.options.ex {
                    write!(out, "{i:7} ")
                } else {
                    write!(out, "{i}\t")
                }
                .map_err(|_| WRITE)?;
            }
            if matches!(how, b'l' | NUMBERED_LIST) || self.options.ex && self.flag("list") {
                // POSIX ed List uses C escapes and three-digit octal.
                for &b in text.iter() {
                    match b {
                        b'\\' => out.write_all(b"\\\\"),
                        b'\t' => out.write_all(b"\\t"),
                        b'\r' => out.write_all(b"\\r"),
                        7 => out.write_all(b"\\a"),
                        8 => out.write_all(b"\\b"),
                        11 => out.write_all(b"\\v"),
                        12 => out.write_all(b"\\f"),
                        b' '..=b'~' => out.write_all(&[b]),
                        _ => write!(out, "\\{b:03o}"),
                    }
                    .map_err(|_| WRITE)?;
                }
                if !self.options.traditional {
                    out.write_all(b"$").map_err(|_| WRITE)?
                }
            } else {
                out.write_all(text).map_err(|_| WRITE)?
            }
            out.write_all(b"\n").map_err(|_| WRITE)?;
        }
        self.buffer.dot = hi;
        Ok(())
    }
    fn global(
        &mut self,
        range: (usize, usize),
        kind: u8,
        mut s: &[u8],
        input: &mut dyn BufRead,
        out: &mut dyn Write,
    ) -> Result<()> {
        if self.in_global {
            return Err("Cannot nest global commands");
        }
        let (lo, hi) = range;
        self.buffer.check(lo, hi)?;
        let delim = take(&mut s)?;
        let (pattern, _) = self.pattern_field(&mut s, delim)?;
        let re = self.regex(&pattern, false)?;
        let positive = matches!(kind, b'g' | b'G');
        let mut ids = Vec::new();
        for line in &self.buffer.lines[lo - 1..hi] {
            self.checkpoint()?;
            if re
                .is_match_bytes(&line.text)
                .map_err(|_| "Invalid pattern")?
                == positive
            {
                ids.push(line.id)
            }
        }
        if s.is_empty() {
            s = b"p"
        }
        self.in_global = true;
        let result = (|| {
            let mut previous = Vec::new();
            let mut hint = lo - 1;
            for id in ids {
                self.checkpoint()?;
                let index = if let Some(relative) = self.buffer.lines[hint.min(self.buffer.len())..]
                    .iter()
                    .position(|l| l.id == id)
                {
                    hint + relative
                } else if let Some(n) = self.buffer.position(id) {
                    n - 1
                } else {
                    continue;
                };
                hint = index;
                self.buffer.dot = index + 1;
                let mut list = s;
                if kind.is_ascii_uppercase() {
                    self.print(index + 1, index + 1, b'p', out)?;
                    out.flush().map_err(|_| WRITE)?;
                    let line = command_line(input)?.ok_or("Unexpected end of file")?;
                    if line.is_empty() {
                        continue;
                    }
                    if line != b"&" {
                        previous = line
                    }
                    if previous.is_empty() {
                        return Err("No previous command");
                    }
                    list = &previous;
                }
                while let Some(cmd) = command_line(&mut list)? {
                    self.execute(&cmd, &mut list, out)?;
                    if self.quit {
                        break;
                    }
                }
                if self.quit {
                    break;
                }
            }
            Ok(())
        })();
        self.in_global = false;
        result
    }
    fn source(&mut self, path: &[u8], out: &mut dyn Write) -> Result<()> {
        // One command file at a time. Prevent recursive source loops.
        if self.depth != 0 || self.in_global {
            return Err("Nested source is unavailable");
        }
        let file = File::open(OsStr::from_bytes(path)).map_err(|_| "Cannot open command file")?;
        let mut reader = BufReader::new(file);
        self.depth += 1;
        let result = (|| {
            while let Some(line) = command_line(&mut reader)? {
                self.command(&line, &mut reader, out)?;
                if self.quit {
                    break;
                }
            }
            Ok(())
        })();
        self.depth -= 1;
        result
    }
    pub(crate) fn execute(
        &mut self,
        line: &[u8],
        input: &mut dyn BufRead,
        out: &mut dyn Write,
    ) -> Result<()> {
        let mut next = Some(line);
        while let Some(part) = next.take() {
            self.checkpoint()?;
            self.single(part, &mut next, input, out)?;
            if self.quit {
                break;
            }
            if next.is_some() && !self.in_global && self.buffer.finish() {
                self.toggle = false
            }
        }
        Ok(())
    }
    fn single<'a>(
        &mut self,
        line: &'a [u8],
        next: &mut Option<&'a [u8]>,
        input: &mut dyn BufRead,
        out: &mut dyn Write,
    ) -> Result<()> {
        let ex = self.options.ex;
        let mut s = line.trim_ascii_start();
        if ex {
            s = s.strip_prefix(b":").unwrap_or(s).trim_ascii_start();
            if s.starts_with(b"\"") || s.is_empty() {
                return Ok(());
            }
        }
        let range = self.addresses(&mut s)?;
        s = s.trim_ascii_start();
        let dot = self.buffer.dot;
        let len = self.buffer.len();
        let (mut lo, mut hi) = range.unwrap_or((dot, dot));
        if s.is_empty() {
            let n = range.map_or(dot + 1, |r| r.1);
            return self.print(n, n, b'p', out);
        }
        let exit_if_clean = ex && s.starts_with(b"x");
        let mut cmd = if ex {
            ex_command(&mut s)?
        } else {
            take(&mut s)?
        };
        if cmd == b'#' && !ex {
            return Ok(());
        }
        if ex {
            if let Some(i) = separator(self, cmd, s)? {
                *next = Some(&s[i + 1..]);
                s = &s[..i];
            }
        }
        if cmd == b'w' && s.starts_with(b"q") {
            cmd = b'X';
            s = &s[1..]
        }
        if exit_if_clean {
            cmd = if self.buffer.modified() { b'X' } else { b'q' }
        }
        if self.in_global && matches!(cmd, b'u' | b'R' | b'e' | b'E' | b'@') {
            return Err("Invalid global command");
        }
        let force =
            ex && matches!(
                cmd,
                b'w' | b'X'
                    | b'q'
                    | b'e'
                    | b'j'
                    | b'g'
                    | b'C'
                    | b'D'
                    | b'I'
                    | b'N'
                    | b'T'
                    | b'L'
                    | b'U'
                    | b'K'
                    | b'a'
                    | b'i'
                    | b'c'
            ) && s.starts_with(b"!");
        if force {
            s = &s[1..]
        }
        if force && cmd == b'g' {
            cmd = b'v'
        }
        if ex && cmd == b'w' && s.trim_ascii_start().starts_with(b">>") {
            cmd = b'W';
            s = &s.trim_ascii_start()[2..]
        }
        let mut reg = b'"';
        if ex && matches!(cmd, b'd' | b'y' | b'x' | b'p' | b'n' | b'l') {
            s = s.trim_ascii_start();
            if matches!(cmd, b'd' | b'y' | b'x')
                && s.first()
                    .is_some_and(|b| b.is_ascii_alphabetic() || cmd == b'x' && b.is_ascii_digit())
            {
                reg = take(&mut s)?;
                s = s.trim_ascii_start();
            }
            if let Some(n) = number(&mut s)? {
                if n == 0 {
                    return Err(ADDRESS);
                }
                lo = hi;
                hi = lo.checked_add(n - 1).ok_or(ADDRESS)?;
            }
        }
        let mut print = None;
        match cmd {
            b'p' | b'l' | b'n' if !ex => {
                let how = ed_suffix(Some(cmd), s)?.unwrap_or(cmd);
                return self.print(lo, hi, how, out);
            }
            b'p' | b'l' | b'n' | b'#' => {
                if !s.trim_ascii().is_empty() {
                    return Err("Invalid command suffix");
                }
                return self.print(lo, hi, cmd, out);
            }
            b'=' => {
                print = self.print_suffix(s)?;
                writeln!(out, "{}", range.map_or(len, |r| r.1)).map_err(|_| WRITE)?;
            }
            b'a' | b'i' | b'c' => {
                print = self.print_suffix(s)?;
                let (at, remove) = match cmd {
                    b'c' => {
                        self.buffer.check(lo, hi)?;
                        (lo - 1, hi - lo + 1)
                    }
                    b'i' => (hi.saturating_sub(1), 0),
                    _ => (hi, 0),
                };
                let auto = ex && !self.options.script && (self.flag("autoindent") != force);
                let mut indent: Vec<u8> = if auto {
                    self.buffer
                        .line(hi)
                        .unwrap_or_default()
                        .iter()
                        .copied()
                        .take_while(|b| matches!(b, b' ' | b'\t'))
                        .collect()
                } else {
                    vec![]
                };
                let mut data = Vec::new();
                loop {
                    match read_line(input) {
                        Ok(Some(mut text)) if text != b"." => {
                            if ex && self.flag("beautify") {
                                text.retain(|b| !b.is_ascii_control() || *b == b'\t');
                            }
                            if auto && !text.is_empty() {
                                text.splice(..0, indent.iter().copied());
                                indent = text
                                    .iter()
                                    .copied()
                                    .take_while(|b| matches!(b, b' ' | b'\t'))
                                    .collect();
                            }
                            data.push(Text::from(text));
                        }
                        Ok(_) => break,
                        Err(err) => {
                            // POSIX ex Asynchronous Events requires keeping
                            // completed lines and discarding the partial line.
                            if self.interrupted() && !data.is_empty() {
                                self.buffer.replace(at, remove, data);
                            }
                            return Err(err);
                        }
                    }
                }
                self.buffer.replace(at, remove, data);
            }
            b'd' | b'y' => {
                print = self.print_suffix(s)?;
                self.buffer.check(lo, hi)?;
                if cmd == b'y' || self.options.ed_compat || ex {
                    self.buffer.yank(lo, hi, reg, ex && cmd == b'd')
                }
                if cmd == b'd' {
                    self.buffer.replace(lo - 1, hi - lo + 1, vec![])
                }
            }
            b'x' => {
                print = self.print_suffix(s)?;
                if hi > len {
                    return Err(ADDRESS);
                }
                let data = self
                    .buffer
                    .registers
                    .get(&reg.to_ascii_lowercase())
                    .ok_or("Nothing to put")?
                    .clone();
                self.buffer.replace(hi, 0, data)
            }
            b'j' => {
                print = self.print_suffix(s)?;
                if lo == hi && (range.is_none() || ex) {
                    hi += 1
                }
                self.buffer.check(lo, hi)?;
                if lo == hi {
                    return if let Some(how) = print {
                        self.print(dot, dot, how, out)
                    } else {
                        Ok(())
                    };
                }
                let mut data = Vec::new();
                for l in &self.buffer.lines[lo - 1..hi] {
                    let mut part = l.text.as_ref();
                    if ex && !force && !data.is_empty() {
                        part = part.trim_ascii_start();
                        if !data.ends_with(b" ") && !part.starts_with(b")") {
                            data.push(b' ')
                        }
                    }
                    data.extend_from_slice(part)
                }
                self.buffer
                    .replace(lo - 1, hi - lo + 1, vec![Text::from(data)])
            }
            b'k' => {
                self.buffer.check(lo, hi)?;
                if ex {
                    s = s.trim_ascii_start();
                }
                let key = take(&mut s)?;
                if !key.is_ascii_lowercase() {
                    return Err("Invalid mark character");
                }
                print = self.print_suffix(s)?;
                self.buffer.mark(key, hi, 0)?;
            }
            b'm' | b't' => {
                self.buffer.check(lo, hi)?;
                let mut dest = self.address(&mut s)?.unwrap_or(dot);
                print = self.print_suffix(s)?;
                if cmd == b'm' {
                    if (lo..hi).contains(&dest) {
                        return Err("Invalid destination");
                    }
                    let block = self.buffer.lines[lo - 1..hi].to_vec();
                    self.buffer.splice(lo - 1, hi - lo + 1, vec![]);
                    if dest >= hi {
                        dest -= hi - lo + 1
                    }
                    self.buffer.splice(dest, 0, block)
                } else {
                    let block = self.buffer.lines[lo - 1..hi]
                        .iter()
                        .map(|l| l.text.clone())
                        .collect();
                    self.buffer.replace(dest, 0, block)
                }
            }
            b'u' | b'R' => {
                print = self.print_suffix(s)?;
                // GNU ed and compatible ex toggle a change on consecutive u.
                // The engine's undo and redo operations remain independent.
                if cmd == b'R' || (self.options.ed_compat || ex) && self.toggle {
                    if !ex || self.toggle {
                        self.buffer.redo()?
                    }
                    self.toggle = false;
                } else {
                    self.buffer.undo()?;
                    self.toggle = true;
                }
            }
            b's' | b'&' => print = self.substitute(lo, hi, s, input, out)?,
            b'V' | b'O' if ex && !self.options.script && !self.in_global => {
                if !s.trim_ascii().is_empty() {
                    return Err("Invalid visual command");
                }
                self.buffer.dot = hi;
                self.visual = true;
                self.open_mode = cmd == b'O';
            }
            b'V' if ex => return Err("visual requires a terminal"),
            b'O' if ex => return Err("open requires a terminal"),
            b'g' | b'v' | b'G' | b'V' => {
                self.global(range.unwrap_or((1, len)), cmd, s, input, out)?
            }
            b'f' | b'r' | b'e' | b'E' | b'w' | b'W' | b'X' => {
                if !ex && !s.is_empty() && !s[0].is_ascii_whitespace() {
                    return Err("Unexpected command suffix");
                }
                self.file_command(cmd, range, s.trim_ascii_start(), force, out)?;
                if cmd == b'X' {
                    self.quit = true
                }
            }
            b'!' => self.escape(range, s, out)?,
            b'A' | b'B' | b'C' | b'D' if ex => self.map_command(
                matches!(cmd, b'A' | b'B'),
                force,
                matches!(cmd, b'B' | b'D'),
                s.trim_ascii_start(),
                out,
            )?,
            b'F' if ex => self.show_args(out)?,
            b'N' | b'L' if ex => self.advance(cmd == b'L', force, s.trim_ascii(), out)?,
            b'I' if ex => {
                if !force && self.buffer.modified() && !self.name.starts_with(b"/") {
                    return Err(MODIFIED);
                }
                let path = if s.trim_ascii().is_empty() {
                    std::env::var_os("HOME").ok_or("HOME is unset")?
                } else {
                    OsStr::from_bytes(&self.filename(s.trim_ascii())?).to_owned()
                };
                std::env::set_current_dir(path).map_err(|_| "Cannot change directory")?;
            }
            b'P' if ex => self.preserve()?,
            b'T' if ex => self.recover(&self.filename(s.trim_ascii())?, force)?,
            b'U' if ex => self.tag(s.trim_ascii(), force)?,
            b'J' if ex => writeln!(out, "Breenix Wonderland ex {}", self.options.version)
                .map_err(|_| WRITE)?,
            b'H' if ex => {
                out.flush().map_err(|_| WRITE)?;
                std::process::Command::new(OsStr::from_bytes(self.value("shell")))
                    .status()
                    .map_err(|_| "Cannot execute shell")?;
            }
            b'K' if ex => {
                if self.flag("autowrite") && self.buffer.modified() && !force {
                    self.file_command(b'w', None, b"", false, out)?;
                }
                out.flush().map_err(|_| WRITE)?;
                bu_sys::process::kill(std::process::id() as i32, bu_sys::signal::SIGSTOP)
                    .map_err(|_| "Cannot suspend")?;
            }
            b'M' if ex => {
                if self.depth > 0 {
                    return Err("Recursive macro");
                }
                let text = self.macro_bytes(*s.trim_ascii().first().ok_or("Missing buffer")?)?;
                self.depth += 1;
                let mut list = text.as_slice();
                let result = (|| {
                    while let Some(line) = command_line(&mut list)? {
                        self.execute(&line, &mut list, out)?;
                    }
                    Ok(())
                })();
                self.depth -= 1;
                result?;
            }
            b'<' | b'>' if ex => {
                s = s.trim_ascii();
                if let Some(n) = number(&mut s)? {
                    lo = hi;
                    hi = hi
                        .checked_add(n)
                        .and_then(|v| v.checked_sub(1))
                        .ok_or(ADDRESS)?;
                }
                print = suffix(s)?;
                self.shift(lo, hi, cmd == b'>')?;
            }
            4 if ex => {
                let rows = self.num("scroll").max(1);
                self.print(hi + 1, (hi + rows).min(len), b'p', out)?;
            }
            b'P' => {
                print = self.print_suffix(s)?;
                self.prompt = !self.prompt
            }
            b'h' | b'H' => {
                print = self.print_suffix(s)?;
                if cmd == b'H' {
                    self.options.verbose = !self.options.verbose
                }
                if cmd == b'h' || self.options.verbose {
                    if let Some(err) = self.last_error {
                        writeln!(out, "{err}").map_err(|_| WRITE)?
                    }
                }
            }
            b'q' | b'Q' => {
                // GNU ed takes a print suffix on q and Q without printing a line.
                if ex && !s.trim_ascii().is_empty() {
                    return Err("Invalid command suffix");
                }
                if !ex {
                    self.print_suffix(s)?;
                }
                if cmd == b'q' && !force && self.buffer.modified() && (!self.warned || ex) {
                    return Err(MODIFIED);
                }
                self.quit = true
            }
            b'S' if ex => self.set(s, out)?,
            b'@' if ex => self.source(&self.filename(s.trim_ascii_start())?, out)?,
            b'z' if ex && matches!(s.first(), Some(b'-' | b'.' | b'=' | b'^')) => {
                let style = take(&mut s)?;
                let rows = number(&mut s)?.unwrap_or_else(|| self.num("window")).max(1);
                let end = match style {
                    b'-' => hi,
                    b'^' => hi.saturating_sub(rows),
                    _ => hi.saturating_add(rows / 2),
                };
                let start = end.saturating_sub(rows - 1).max(1);
                self.print(start, end.min(len), suffix(s)?.unwrap_or(b'p'), out)?;
                if style == b'=' {
                    self.buffer.focus(hi);
                }
            }
            b'z' => {
                let start = if ex && s.starts_with(b"+") {
                    s = &s[1..];
                    hi + 1
                } else if range.is_some() {
                    hi
                } else {
                    dot + 1
                };
                if let Some(n) = number(&mut s)? {
                    self.options.window = Some(n)
                }
                // GNU ed's LINES and the suite terminal's 24 rows leave a prompt line.
                // ex z+ includes the next line and a window of following lines.
                let rows = self.options.window.unwrap_or(23);
                let end = start
                    .saturating_add(rows.saturating_sub(usize::from(!ex)))
                    .min(len);
                // GNU ed rejects the scroll's first line before its suffix.
                if !ex && (start == 0 || start > len) {
                    return Err(ADDRESS);
                }
                let how = self.print_suffix(s)?.unwrap_or(b'p');
                self.print(start, end, how, out)?;
            }
            _ => return Err(UNKNOWN),
        }
        if let Some(how) = print {
            let n = self.buffer.dot;
            self.print(n, n, how, out)?
        }
        Ok(())
    }
}
