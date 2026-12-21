use super::{buffer, diagnostic, file, Editor, Result, FILTER_FAILED, MODIFIED, WRITE};
use std::{
    ffi::OsStr,
    fs,
    io::{self, Read, Seek, Write},
    os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
};

fn strip_crlf(data: &mut Vec<u8>) {
    let mut end = 0;
    for i in 0..data.len() {
        if data[i] != b'\r' || data.get(i + 1) != Some(&b'\n') {
            data[end] = data[i];
            end += 1;
        }
    }
    data.truncate(end);
}

impl Editor {
    // POSIX.1-2024 ed, Asynchronous Events. Run after unwinding the
    // interrupted command, even if the terminal can no longer print.
    pub(crate) fn hangup(&mut self, out: &mut dyn Write) -> u8 {
        let dirty = self.buffer.modified();
        if self.options.ex && dirty {
            let _ = self.preserve();
        }
        if dirty && !self.buffer.is_empty() {
            let bytes = self.buffer.bytes();
            let current = Path::new(OsStr::from_bytes(&self.name));
            let save = |dir: &Path| file::save_recovery(dir, current, &bytes);
            if save(Path::new(".")).is_err()
                && std::env::var_os("HOME")
                    .filter(|home| !home.is_empty())
                    .is_none_or(|home| save(Path::new(&home)).is_err())
            {
                return 1;
            }
            let _ = self.count(bytes.len(), out);
        }
        // POSIX ex exits unsuccessfully. GNU ed's hangup capture exits 0.
        u8::from(self.options.ex)
    }
    fn checked(&self, name: &[u8]) -> Result<()> {
        if name.is_empty() {
            return Err("No current filename");
        }
        // GNU ed(1), --unsafe-names. Shell operands are commands, not paths.
        if !self.options.ex
            && !self.options.unsafe_names
            && !name.starts_with(b"!")
            && name.iter().any(|b| (1..=31).contains(b))
        {
            return Err("Control characters 1-31 not allowed in file names");
        }
        if self.options.restricted {
            if name.starts_with(b"!") {
                return Err("Shell access restricted");
            }
            if name.contains(&b'/') || name == b".." {
                return Err("Directory access restricted");
            }
        }
        Ok(())
    }
    fn io_error(&self, name: &[u8], err: io::Error) {
        if !self.options.quiet && !self.options.ex {
            let _ = diagnostic(name, &bu_diag::file_error(&err));
        }
    }
    fn count(&self, n: usize, out: &mut dyn Write) -> Result<()> {
        if !self.options.script && !self.options.ex {
            writeln!(out, "{n}").map_err(|_| WRITE)?
        }
        Ok(())
    }
    fn shell(&mut self, cmd: &[u8], out: &mut dyn Write) -> Result<Command> {
        if self.options.ex {
            if self.buffer.modified() && self.flag("autowrite") {
                self.file_command(b'w', None, b"", false, out)?;
            }
            if !self.options.script && self.buffer.modified() && self.flag("warn") {
                writeln!(out, "Unsaved changes").map_err(|_| WRITE)?;
            }
            out.flush().map_err(|_| WRITE)?;
            return self.ex_shell(cmd);
        }
        if self.options.restricted {
            return Err("Shell access restricted");
        }
        let mut text = Vec::new();
        let mut expanded = false;
        let mut rest = cmd;
        if let Some(tail) = cmd.strip_prefix(b"!") {
            if self.last_shell.is_empty() {
                return Err("No previous command");
            }
            text.extend_from_slice(&self.last_shell);
            rest = tail;
            expanded = true;
        }
        while let Some((&c, tail)) = rest.split_first() {
            rest = tail;
            if c == b'\\' && tail.starts_with(b"%") {
                rest = &tail[1..];
                text.push(b'%')
            } else if c == b'%' {
                self.checked(&self.name)?;
                // Quote file names as one shell word, including embedded quotes.
                text.push(b'\'');
                for &b in &self.name {
                    if b == b'\'' {
                        text.extend_from_slice(b"'\\''")
                    } else {
                        text.push(b)
                    }
                }
                text.push(b'\'');
                expanded = true
            } else {
                text.push(c)
            }
        }
        if expanded {
            out.write_all(&text)
                .and_then(|_| out.write_all(b"\n"))
                .map_err(|_| WRITE)?;
        }
        out.flush().map_err(|_| WRITE)?;
        self.last_shell = text;
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(OsStr::from_bytes(&self.last_shell));
        Ok(command)
    }
    // POSIX ex Escape. Only user-entered shell text is program source.
    // Pass filenames through the environment even for quoted placeholders
    // and repeated commands. No byte of a pathname enters the script.
    fn ex_shell(&mut self, cmd: &[u8]) -> Result<Command> {
        let mut script = Vec::new();
        let mut quote = 0;
        let mut it = cmd.iter().copied().peekable();
        while let Some(b) = it.next() {
            match b {
                b'\\' => {
                    if !matches!(it.peek(), Some(b'%' | b'#' | b'!')) {
                        script.push(b);
                    }
                    if let Some(next) = it.next() {
                        script.push(next);
                    }
                }
                b'\'' | b'"' => {
                    if quote == b {
                        quote = 0;
                    } else if quote == 0 {
                        quote = b;
                    }
                    script.push(b);
                }
                b'%' | b'#' => {
                    let (name, var) = if b == b'%' {
                        (&self.name, b"${EX_CURRENT}" as &[u8])
                    } else {
                        (&self.alternate, b"${EX_ALTERNATE}" as &[u8])
                    };
                    self.checked(name)?;
                    let delimiter = match quote {
                        b'"' => b"" as &[u8],
                        b'\'' => b"'\"",
                        _ => b"\"",
                    };
                    script.extend_from_slice(delimiter);
                    script.extend_from_slice(var);
                    script.extend(delimiter.iter().rev());
                }
                b'!' => {
                    if self.last_shell.is_empty() {
                        return Err("No previous command");
                    }
                    script.extend_from_slice(&self.last_shell);
                }
                _ => script.push(b),
            }
        }
        self.last_shell = script;
        let mut command = Command::new(OsStr::from_bytes(self.value("shell")));
        command
            .arg("-c")
            .arg(OsStr::from_bytes(&self.last_shell))
            .env("EX_CURRENT", OsStr::from_bytes(&self.name))
            .env("EX_ALTERNATE", OsStr::from_bytes(&self.alternate));
        Ok(command)
    }
    pub fn filter(&mut self, lo: usize, hi: usize, cmd: &[u8], out: &mut dyn Write) -> Result<()> {
        self.buffer.check(lo, hi)?;
        // Spool stdin on an unlinked descriptor so feeding a large range
        // cannot block the output drain. POSIX open(O_EXCL), unlink and lseek.
        // Two editors can filter at once in one process.
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!(".ex-filter-{}-{number}", std::process::id());
        let path = std::env::temp_dir().join(name);
        let mut input = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|_| "Cannot stage filter input")?;
        fs::remove_file(path).map_err(|_| "Cannot unlink filter input")?;
        input
            .write_all(&self.buffer.range(lo, hi))
            .and_then(|_| input.rewind())
            .map_err(|_| WRITE)?;
        // POSIX ex Escape merges the streams in write order. Drain the
        // shared pipe before waiting, and reap the child even on read error.
        let (mut reader, writer) = io::pipe().map_err(|_| "Cannot open filter pipe")?;
        let stderr = writer
            .try_clone()
            .map_err(|_| "Cannot duplicate filter pipe")?;
        let mut child = self
            .ex_shell(cmd)?
            .stdin(input)
            .stdout(writer)
            .stderr(stderr)
            .spawn()
            .map_err(|_| "Cannot execute filter")?;
        let mut data = Vec::new();
        let read = reader.read_to_end(&mut data);
        drop(reader);
        let status = child.wait().map_err(|_| "Cannot wait for filter")?;
        read.map_err(|_| "Cannot read filter output")?;
        strip_crlf(&mut data);
        if !status.success() {
            out.write_all(&data).map_err(|_| WRITE)?;
            return Err(FILTER_FAILED);
        }
        self.buffer.yank(lo, hi, b'"', true);
        self.buffer
            .replace(lo - 1, hi - lo + 1, buffer::split(&data));
        self.buffer.focus(lo);
        Ok(())
    }
    fn bang(&self, out: &mut dyn Write) -> Result<()> {
        if !self.options.script && !self.options.ex {
            writeln!(out, "!").map_err(|_| WRITE)?
        }
        Ok(())
    }
    pub(crate) fn escape(
        &mut self,
        range: Option<(usize, usize)>,
        cmd: &[u8],
        out: &mut dyn Write,
    ) -> Result<()> {
        let result = if let Some((lo, hi)) = range.filter(|_| self.options.ex) {
            self.filter(lo, hi, cmd, out)
        } else {
            self.shell(cmd, out)?
                .status()
                .map_err(|_| "Cannot execute shell")?;
            Ok(())
        };
        if !self.options.script && matches!(result, Ok(()) | Err(FILTER_FAILED)) {
            writeln!(out, "!").map_err(|_| WRITE)?;
        }
        result
    }
    fn read(
        &mut self,
        name: &[u8],
        startup: bool,
        pipe: bool,
        out: &mut dyn Write,
    ) -> Result<Vec<u8>> {
        self.checked(name)?;
        let mut data = if pipe {
            let cmd = &name[1..];
            let child = self
                .shell(cmd, out)?
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .output()
                .map_err(|_| "Cannot open input pipe")?;
            self.bang(out)?;
            child.stdout
        } else {
            match fs::read(OsStr::from_bytes(name)) {
                Ok(data) => data,
                Err(e) => {
                    let missing = e.kind() == io::ErrorKind::NotFound;
                    self.io_error(name, e);
                    if startup && missing && self.script_lines.is_none() {
                        // GNU ed keeps the failure for h and H without
                        // counting it against the exit status. A script
                        // (regular-file standard input) ends instead.
                        if !self.options.ex {
                            self.last_error = Some("Cannot open input file");
                        }
                        return Ok(Vec::new());
                    }
                    return Err("Cannot open input file");
                }
            }
        };
        if !data.is_empty() && !data.ends_with(b"\n") && !data.contains(&0) && !self.options.ex {
            data.push(b'\n');
            if !self.options.script {
                writeln!(out, "Newline appended").map_err(|_| WRITE)?
            }
        }
        if self.options.strip_cr {
            strip_crlf(&mut data);
        }
        self.count(data.len(), out)?;
        Ok(data)
    }
    pub(crate) fn load(&mut self, name: &[u8], data: &[u8]) {
        if self.options.ex && self.name != name {
            self.alternate = self.name.clone();
        }
        self.toggle = false;
        self.buffer
            .load(data, !data.is_empty() && !data.ends_with(b"\n"));
        self.renamed = false;
        if self.options.ex || !name.starts_with(b"!") {
            self.name = name.to_vec()
        }
    }
    pub fn open(&mut self, name: &[u8], out: &mut dyn Write) -> Result<()> {
        let data = self.read(name, true, !self.options.ex && name.starts_with(b"!"), out)?;
        self.load(name, &data);
        Ok(())
    }
    pub(crate) fn filename(&self, arg: &[u8]) -> Result<Vec<u8>> {
        if !self.options.ex || !arg.contains(&b'%') && !arg.contains(&b'#') && !arg.contains(&b'\\')
        {
            return Ok(arg.to_vec());
        }
        let mut name = Vec::new();
        let mut bytes = arg.iter().copied().peekable();
        while let Some(b) = bytes.next() {
            match b {
                b'#' => {
                    self.checked(&self.alternate)?;
                    name.extend_from_slice(&self.alternate);
                }
                b'%' => {
                    self.checked(&self.name)?;
                    name.extend_from_slice(&self.name);
                }
                b'\\' if matches!(bytes.peek(), Some(b'%' | b'#' | b' ' | b'\\')) => {
                    name.push(bytes.next().unwrap());
                }
                _ => name.push(b),
            }
        }
        Ok(name)
    }
    pub(crate) fn file_command(
        &mut self,
        cmd: u8,
        range: Option<(usize, usize)>,
        arg: &[u8],
        force: bool,
        out: &mut dyn Write,
    ) -> Result<()> {
        // Decide whether this is a shell command before expanding a
        // pathname. The current file's name may itself begin with '!'.
        let pipe = arg.starts_with(b"!")
            || (!self.options.ex && arg.is_empty() && self.name.starts_with(b"!"));
        let name = if arg.is_empty() {
            self.name.clone()
        } else if pipe {
            arg.to_vec()
        } else {
            self.filename(arg)?
        };
        self.checked(&name)?;
        let path = Path::new(OsStr::from_bytes(&name));
        match cmd {
            b'f' => {
                if pipe {
                    return Err("Invalid filename");
                }
                self.renamed |= self.name != name;
                self.name = name;
                for &b in &self.name {
                    if !self.options.ex && b.is_ascii_control() {
                        write!(out, "\\{b:03o}").map_err(|_| WRITE)?;
                    } else {
                        out.write_all(&[b]).map_err(|_| WRITE)?;
                    }
                }
                writeln!(out).map_err(|_| WRITE)?;
            }
            b'e' | b'E' => {
                // POSIX ex Edit requires ! even after a previous warning.
                // Only ed accepts a repeated command as confirmation.
                if cmd == b'e'
                    && !force
                    && self.buffer.modified()
                    && (self.options.ex || !self.warned)
                {
                    return Err(MODIFIED);
                }
                let data = self.read(&name, self.options.ex, pipe && !self.options.ex, out)?;
                self.load(&name, &data);
                if self.options.ex {
                    self.buffer.focus(1);
                }
            }
            b'r' => {
                let at = range.map_or(
                    if self.options.ex {
                        self.buffer.dot
                    } else {
                        self.buffer.len()
                    },
                    |r| r.1,
                );
                let data = self.read(&name, false, pipe, out)?;
                self.buffer.replace(at, 0, buffer::split(&data));
                if self.name.is_empty() && !pipe {
                    self.renamed = true;
                    self.name = name
                }
            }
            _ => {
                let (lo, hi) = range.unwrap_or((1, self.buffer.len()));
                if range.is_some() {
                    self.buffer.check(lo, hi)?
                }
                let full = lo == 1 && hi == self.buffer.len();
                let current = self.name == name;
                if self.options.ex && !force && !pipe {
                    if self.options.readonly {
                        return Err("File is read-only");
                    }
                    if path.try_exists().map_err(|_| "Cannot check output file")? {
                        if (!current || self.renamed) && !self.flag("writeany") {
                            return Err("File exists");
                        }
                        if !full {
                            return Err("Partial write requires !");
                        }
                    }
                }
                let bytes = self.buffer.range(lo, hi);
                if pipe {
                    let mut child = self
                        .shell(&name[1..], out)?
                        .stdin(Stdio::piped())
                        .spawn()
                        .map_err(|_| "Cannot open output pipe")?;
                    let sent = child.stdin.take().ok_or(WRITE)?.write_all(&bytes);
                    let status = child.wait().map_err(|_| WRITE)?;
                    // diff returns 1 for different files even after a successful write.
                    if sent.is_err() || self.options.ex && !status.success() {
                        return Err(WRITE);
                    }
                    self.bang(out)?;
                } else {
                    let result = if cmd == b'W' {
                        fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(path)
                            .and_then(|mut f| f.write_all(&bytes))
                    } else {
                        file::replace(path, |f| f.write_all(&bytes))
                    };
                    result.map_err(|e| {
                        if self.options.ex && e.kind() == io::ErrorKind::StorageFull {
                            return "No space left on device";
                        }
                        self.io_error(&name, e);
                        "Cannot open output file"
                    })?;
                    if full && cmd != b'W' && (!self.options.ex || current || self.name.is_empty())
                    {
                        self.buffer.saved()
                    }
                    if self.name.is_empty() {
                        self.name = name
                    }
                    if current {
                        self.renamed = false
                    }
                }
                self.count(bytes.len(), out)?;
            }
        }
        Ok(())
    }
}
