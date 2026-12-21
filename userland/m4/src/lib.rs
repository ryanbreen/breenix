#![forbid(unsafe_code)]
mod eval;
mod frozen;

mod cli;
mod strings;
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    cli::main(argv)
}
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

type Bytes = Vec<u8>;
type Args = Vec<Bytes>;
type Result<T> = io::Result<T>;

const BUILTINS:&str="changecom changequote decr define defn divert divnum dnl dumpdef errprint eval ifdef ifelse include incr index len m4exit m4wrap maketemp popdef pushdef shift sinclude substr syscmd sysval traceoff traceon translit undefine undivert";
const EXTENSIONS:&str="__file__ __line__ __program__ builtin debugfile debugmode esyscmd format indir mkstemp patsubst regexp";

#[derive(Clone)]
enum Definition {
    Text(Bytes),
    Builtin(&'static str),
}
struct Call {
    def: Definition,
    name: Bytes,
    args: Args,
    parens: usize,
    leading: bool,
}
struct Source {
    name: Bytes,
    line: usize,
    reader: Box<dyn Read>,
    pending: VecDeque<u8>,
    expanded: usize,
    eof: bool,
    silent: bool,
}

struct Processor<W> {
    out: W,
    defs: HashMap<Bytes, Vec<Definition>>,
    left: Bytes,
    right: Bytes,
    comment: Bytes,
    stop: Bytes,
    files: Vec<Source>,
    stack: Vec<Call>,
    dirs: Vec<PathBuf>,
    wrap: Args,
    diversions: BTreeMap<i32, Bytes>,
    dest: i32,
    trace: HashSet<Bytes>,
    trace_all: bool,
    flags: Bytes,
    debug: Box<dyn Write>,
    arglen: usize,
    limit: usize,
    quiet: bool,
    sequence: Option<bu_regex::Regex>,
    fatal: u8,
    status: u8,
    exit: bool,
    traditional: bool,
    sysval: i32,
    sync: bool,
    line_start: bool,
    last_line: usize,
    last_file: Bytes,
}

fn int(s: &[u8]) -> i32 {
    std::str::from_utf8(s.trim_ascii())
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}
fn arg(a: &[Bytes], idx: usize) -> &[u8] {
    a.get(idx).map(Vec::as_slice).unwrap_or_default()
}
fn decimal(n: impl ToString) -> Bytes {
    n.to_string().into_bytes()
}

impl<W: Write> Processor<W> {
    fn new(out: W, prefix: bool, traditional: bool) -> Self {
        let mut defs = HashMap::new();
        let pre = if prefix { "m4_" } else { "" };
        for name in BUILTINS
            .split_whitespace()
            .chain(EXTENSIONS.split_whitespace().filter(|_| !traditional))
        {
            defs.insert(
                format!("{pre}{name}").into_bytes(),
                vec![Definition::Builtin(name)],
            );
        }
        for name in if traditional {
            &["unix"][..]
        } else {
            &["__gnu__", "__unix__"]
        } {
            defs.insert(
                format!("{pre}{name}").into_bytes(),
                vec![Definition::Text(Vec::new())],
            );
        }
        Self {
            out,
            defs,
            left: vec![96],
            right: vec![39],
            comment: vec![b'#'],
            stop: vec![10],
            files: vec![],
            stack: vec![],
            dirs: vec![],
            wrap: vec![],
            diversions: BTreeMap::new(),
            dest: 0,
            trace: HashSet::new(),
            trace_all: false,
            flags: vec![],
            debug: Box::new(io::stderr()),
            arglen: 0,
            limit: 1024,
            quiet: false,
            sequence: None,
            fatal: 0,
            status: 0,
            exit: false,
            traditional,
            sysval: 0,
            sync: false,
            line_start: true,
            last_line: 0,
            last_file: vec![],
        }
    }
    fn prepend(&mut self, text: &[u8]) {
        let f = self.files.last_mut().unwrap();
        f.expanded += text.len();
        for &b in text.iter().rev() {
            f.pending.push_front(b);
        }
    }
    fn source(&mut self, name: &[u8], reader: impl Read + 'static, silent: bool) {
        self.files.push(Source {
            name: name.to_vec(),
            line: 1,
            reader: Box::new(reader),
            pending: VecDeque::new(),
            expanded: 0,
            eof: false,
            silent,
        });
    }

    // Only request bytes the scanner actually needs. Lookahead may span
    // an include boundary, but must not advance the caller's line number.
    fn peek(&mut self, mut index: usize) -> Result<Option<u8>> {
        for depth in (0..self.files.len()).rev() {
            let (parents, inputs) = self.files.split_at_mut(depth);
            let f = &mut inputs[0];
            while index >= f.pending.len() && !f.eof {
                self.out.flush()?;
                let mut buf = [0; 8192];
                let n = match f.reader.read(&mut buf) {
                    Ok(n) => n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        // End only this input. Lookahead may already have
                        // buffered bytes from it or from a nested include.
                        if !f.silent {
                            self.status = 1;
                            Self::report_file_error(parents, &f.name, e)?;
                        }
                        0
                    }
                };
                f.eof = n == 0;
                f.pending.extend(&buf[..n]);
            }
            if let Some(&b) = f.pending.get(index) {
                return Ok(Some(b));
            }
            index -= f.pending.len();
        }
        Ok(None)
    }
    fn resume(&mut self) {
        while self.files.len() > 1
            && self
                .files
                .last()
                .is_some_and(|f| f.eof && f.pending.is_empty())
        {
            self.files.pop();
        }
    }
    // Called only after lookahead has established that the byte exists.
    fn pop(&mut self) -> u8 {
        self.resume();
        let f = self.files.last_mut().unwrap();
        let b = f.pending.pop_front().unwrap();
        if f.expanded > 0 {
            f.expanded -= 1;
        } else {
            f.line += usize::from(b == 10);
        }
        b
    }
    fn discard(&mut self, n: usize) {
        for _ in 0..n {
            self.pop();
        }
    }
    fn starts(&mut self, delimiter: fn(&Self) -> &[u8]) -> Result<bool> {
        let len = delimiter(self).len();
        for i in 0..len {
            if self.peek(i)? != Some(delimiter(self)[i]) {
                return Ok(false);
            }
        }
        Ok(len != 0)
    }
    fn location(&self) -> Bytes {
        Self::location_in(&self.files)
    }
    fn location_in(files: &[Source]) -> Bytes {
        let Some(f) = files.last() else {
            return b"m4: ".to_vec();
        };
        [b"m4:", f.name.as_slice(), b":", &decimal(f.line), b": "].concat()
    }
    fn warn(&mut self, msg: &[u8]) -> Result<()> {
        if !self.quiet {
            io::stderr()
                .write_all(&[self.location().as_slice(), b"Warning: ", msg, b"\n"].concat())?;
            if self.fatal > 0 {
                self.status = 1;
            }
            if self.fatal > 1 {
                self.exit = true;
            }
        }
        Ok(())
    }
    fn emit(&mut self, s: &[u8]) -> Result<()> {
        if self.dest > 0 {
            self.diversions.entry(self.dest).or_default().extend(s);
        } else if self.dest == 0 {
            if self.sync && !s.is_empty() {
                if let Some(f) = self.files.last() {
                    if self.line_start && (self.last_line != f.line || self.last_file != f.name) {
                        write!(self.out, "#line {}", f.line)?;
                        if self.last_file != f.name {
                            self.out.write_all(b" \"")?;
                            self.out.write_all(&f.name)?;
                            self.out.write_all(b"\"")?;
                            self.last_file.clone_from(&f.name);
                        }
                        self.out.write_all(b"\n")?;
                        self.last_line = f.line;
                    }
                }
                self.line_start = s.ends_with(b"\n");
                self.last_line += s.iter().filter(|&&b| b == 10).count();
            }
            self.out.write_all(s)?;
        }
        Ok(())
    }
    fn literal(&mut self, s: &[u8]) -> Result<()> {
        if let Some(call) = self.stack.last_mut() {
            call.leading = false;
            call.args.last_mut().unwrap().extend(s);
            Ok(())
        } else {
            self.emit(s)
        }
    }
    fn quoted(&self, s: &[u8]) -> Bytes {
        [self.left.as_slice(), s, &self.right].concat()
    }
    fn delimited(&mut self, comment: bool) -> Result<()> {
        let open: fn(&Self) -> &[u8] = if comment { |m| &m.comment } else { |m| &m.left };
        let close: fn(&Self) -> &[u8] = if comment { |m| &m.stop } else { |m| &m.right };
        self.discard(open(self).len());
        let mut text = if comment {
            open(self).to_vec()
        } else {
            Vec::new()
        };
        let mut depth = 1;
        loop {
            if self.starts(close)? {
                depth -= 1;
                self.discard(close(self).len());
                if depth > 0 || comment {
                    text.extend(close(self))
                }
                if depth == 0 {
                    break;
                }
            } else if !comment && self.starts(open)? {
                depth += 1;
                self.discard(open(self).len());
                text.extend(open(self));
            } else if self.peek(0)?.is_some() {
                text.push(self.pop())
            } else if comment {
                break;
            } else {
                return Err(io::Error::other("ERROR: end of file in string"));
            }
        }
        self.literal(&text)
    }
    fn word(&mut self) -> Result<()> {
        let mut name = Vec::new();
        while self
            .peek(0)?
            .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            name.push(self.pop())
        }
        let Some(def) = self.defs.get(&name).and_then(|v| v.last()).cloned() else {
            return self.literal(&name);
        };
        let parens = self.peek(0)? == Some(b'(');
        if !parens
            && matches!(def,Definition::Builtin(n) if !matches!(n,"changequote"|"changecom"|"divert"|"divnum"|"dnl"|"dumpdef"|"m4exit"|"sysval"|"traceon"|"traceoff"|"undivert"|"__file__"|"__line__"|"__program__"|"debugfile"|"debugmode"))
        {
            return self.literal(&name);
        }
        if self.stack.len() == self.limit {
            return Err(io::Error::other(format!(
                "recursion limit of {} exceeded, use -L<N> to change it",
                self.limit
            )));
        }
        let mut call = Call {
            def,
            name,
            args: vec![],
            parens: 0,
            leading: true,
        };
        if parens {
            self.pop();
            call.args.push(vec![]);
            self.stack.push(call);
            Ok(())
        } else {
            self.expand(call)
        }
    }
    fn process(&mut self, name: &[u8], text: &[u8]) -> Result<()> {
        self.stream(name, io::Cursor::new(text.to_vec()))
    }
    fn stream(&mut self, name: &[u8], reader: impl Read + 'static) -> Result<()> {
        self.source(name, reader, false);
        while !self.exit {
            let Some(b) = self.peek(0)? else { break };
            self.resume();
            if self.starts(|m| &m.left)? {
                self.delimited(false)?;
                continue;
            }
            if self.starts(|m| &m.comment)? {
                self.delimited(true)?;
                continue;
            }
            if b.is_ascii_alphabetic() || b == b'_' {
                self.word()?;
                continue;
            }
            self.pop();
            if let Some(call) = self.stack.last_mut() {
                match b {
                    b'(' => call.parens += 1,
                    b')' if call.parens == 0 => {
                        let call = self.stack.pop().unwrap();
                        self.expand(call)?;
                        continue;
                    }
                    b')' => call.parens -= 1,
                    b',' if call.parens == 0 => {
                        call.args.push(vec![]);
                        call.leading = true;
                        continue;
                    }
                    _ if call.leading && b.is_ascii_whitespace() => continue,
                    _ => (),
                }
            }
            self.literal(&[b])?;
        }
        if !self.exit && !self.stack.is_empty() {
            return Err(io::Error::other("ERROR: end of file in argument list"));
        }
        self.files.clear();
        Ok(())
    }

    fn substitute(&self, body: &[u8], name: &[u8], args: &[Bytes]) -> Bytes {
        let mut out = Vec::new();
        let mut i = 0;
        while i < body.len() {
            let b = body[i];
            i += 1;
            if b == b'$' && i < body.len() {
                match body[i] {
                    b'#' => out.extend(decimal(args.len())),
                    b'0'..=b'9' => {
                        let start = i;
                        if !self.traditional {
                            while body.get(i + 1).is_some_and(u8::is_ascii_digit) {
                                i += 1
                            }
                        }
                        if let Some(n) = std::str::from_utf8(&body[start..=i])
                            .ok()
                            .and_then(|s| s.parse::<usize>().ok())
                        {
                            out.extend(if n == 0 { name } else { arg(args, n - 1) });
                        }
                    }
                    b'*' | b'@' => {
                        for (idx, a) in args.iter().enumerate() {
                            if idx > 0 {
                                out.push(b',')
                            }
                            if body[i] == b'@' {
                                out.extend(self.quoted(a))
                            } else {
                                out.extend(a)
                            }
                        }
                    }
                    _ => {
                        out.push(b);
                        continue;
                    }
                }
                i += 1;
            } else {
                out.push(b)
            }
        }
        out
    }

    fn expand(&mut self, call: Call) -> Result<()> {
        let Call {
            name, def, args, ..
        } = call;
        let trace = self.trace_all || self.trace.contains(&name);
        let text = match def {
            Definition::Text(body) => self.substitute(&body, &name, &args),
            Definition::Builtin(op) => self.builtin(op, &args)?,
        };
        if trace {
            let mut line = format!("m4trace: -{}- ", self.stack.len() + 1).into_bytes();
            line.extend(&name);
            let show = |s: &[u8]| {
                let v = if self.arglen > 0 && s.len() > self.arglen {
                    [&s[..self.arglen], b"..."].concat()
                } else {
                    s.to_vec()
                };
                if self.flags.contains(&b'q') {
                    self.quoted(&v)
                } else {
                    v
                }
            };
            if self.flags.contains(&b'a') && !args.is_empty() {
                line.push(b'(');
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        line.extend(b", ")
                    }
                    line.extend(show(a))
                }
                line.push(b')');
            }
            if self.flags.contains(&b'e') && !text.is_empty() {
                line.extend(b" -> ");
                line.extend(show(&text))
            }
            line.push(10);
            self.debug.write_all(&line)?;
        }
        self.prepend(&text);
        Ok(())
    }
}

impl<W: Write> Processor<W> {
    fn define(&mut self, name: &[u8], value: Definition, push: bool) {
        let entries = self.defs.entry(name.to_vec()).or_default();
        if !push {
            entries.pop();
        }
        entries.push(value);
    }
    fn file(&self, name: &[u8]) -> io::Result<(Bytes, Bytes)> {
        let (path, mut file) = self.open(name)?;
        let mut data = Vec::new();
        file.read_to_end(&mut data)?;
        Ok((path, data))
    }
    fn open(&self, name: &[u8]) -> io::Result<(Bytes, std::fs::File)> {
        let path = std::path::Path::new(OsStr::from_bytes(name));
        let mut err = std::fs::File::open(path);
        if path.is_relative() && err.is_err() {
            for dir in &self.dirs {
                let path = dir.join(path);
                err = std::fs::File::open(&path);
                if let Ok(text) = err {
                    return Ok((path.as_os_str().as_bytes().to_vec(), text));
                }
            }
        }
        err.map(|data| (name.to_vec(), data))
    }
    fn undivert(&mut self, n: i32) -> Result<()> {
        if n != self.dest {
            if let Some(data) = self.diversions.remove(&n) {
                self.emit(&data)?;
            }
        }
        Ok(())
    }
    fn drain(&mut self) -> Result<()> {
        for key in self.diversions.keys().copied().collect::<Vec<_>>() {
            self.undivert(key)?
        }
        Ok(())
    }
    fn builtin(&mut self, mut op: &'static str, mut args: &[Bytes]) -> Result<Bytes> {
        // An indirect call consumes its target before dispatching again.
        while matches!(op, "builtin" | "indir") {
            let target = arg(args, 0);
            let def = if op == "builtin" {
                BUILTINS
                    .split_whitespace()
                    .chain(EXTENSIONS.split_whitespace())
                    .find(|s| s.as_bytes() == target)
                    .map(Definition::Builtin)
            } else {
                self.defs.get(target).and_then(|v| v.last()).cloned()
            };
            args = args.get(1..).unwrap_or_default();
            match def {
                Some(Definition::Builtin(n)) => op = n,
                Some(Definition::Text(s)) => return Ok(self.substitute(&s, target, args)),
                None => {
                    self.diagnostic(&[b"undefined macro `", target, b"'"].concat())?;
                    return Ok(Vec::new());
                }
            }
        }
        let x = arg(args, 0);
        let y = arg(args, 1);
        let z = arg(args, 2);
        let mut out = Vec::new();
        match op {
            "define" | "pushdef" => {
                let mut pos = 0;
                while let Some(re) = &self.sequence {
                    let Some(hit) = re.find_at_bytes(y, pos).map_err(io::Error::other)? else {
                        break;
                    };
                    if hit.is_empty() {
                        if hit.end == y.len() {
                            break;
                        }
                        pos = hit.end + strings::step(&y[hit.end..]);
                        continue;
                    }
                    pos = hit.end;
                    self.warn(
                        &[
                            b"definition of `",
                            x,
                            b"' contains sequence `",
                            &y[hit],
                            b"'",
                        ]
                        .concat(),
                    )?;
                }
                self.define(x, Definition::Text(y.to_vec()), op == "pushdef")
            }
            "undefine" | "popdef" => {
                for name in args {
                    if op == "undefine"
                        || self.defs.get_mut(name).is_some_and(|v| {
                            v.pop();
                            v.is_empty()
                        })
                    {
                        self.defs.remove(name);
                    }
                }
            }
            "defn" => {
                for name in args {
                    if let Some(Definition::Text(v)) = self.defs.get(name).and_then(|v| v.last()) {
                        out.extend(self.quoted(v))
                    }
                }
            }
            "dumpdef" => {
                let mut names = if args.is_empty() {
                    self.defs.keys().cloned().collect::<Args>()
                } else {
                    args.to_vec()
                };
                names.sort();
                for name in names {
                    if let Some(def) = self.defs.get(&name).and_then(|v| v.last()) {
                        self.debug.write_all(&name)?;
                        self.debug.write_all(b":\t")?;
                        match def {
                            Definition::Text(v) => self.debug.write_all(v)?,
                            Definition::Builtin(n) => write!(self.debug, "<{n}>")?,
                        }
                        self.debug.write_all(b"\n")?;
                    }
                }
            }
            "ifdef" => out.extend(if self.defs.contains_key(x) { y } else { z }),
            "ifelse" => {
                if args.len() > 1 {
                    while args.len() >= 3 {
                        if args[0] == args[1] {
                            return Ok(args[2].clone());
                        }
                        args = &args[3..];
                    }
                    out.extend(arg(args, 0));
                }
            }
            "shift" => {
                for (i, a) in args.iter().skip(1).enumerate() {
                    if i > 0 {
                        out.push(b',')
                    }
                    out.extend(self.quoted(a))
                }
            }
            "changequote" => {
                self.left = args.first().cloned().unwrap_or_else(|| vec![96]);
                self.right = if y.is_empty() { vec![39] } else { y.to_vec() };
            }
            "changecom" => {
                self.comment = x.to_vec();
                self.stop = if y.is_empty() { vec![10] } else { y.to_vec() };
            }
            "dnl" => {
                while self.peek(0)?.is_some() {
                    if self.pop() == 10 {
                        break;
                    }
                }
            }
            "divnum" => out = decimal(self.dest),
            "divert" => self.dest = int(x),
            "undivert" if args.is_empty() => self.drain()?,
            "undivert" => {
                for a in args {
                    if let Some(n) = std::str::from_utf8(a).ok().and_then(|s| s.parse().ok()) {
                        self.undivert(n)?
                    } else if !self.traditional {
                        match self.file(a) {
                            Ok((_, data)) => self.emit(&data)?,
                            Err(e) => self.file_error(a, e)?,
                        }
                    }
                }
            }
            "m4wrap" => self.wrap.push(if self.traditional {
                x.to_vec()
            } else {
                args.join(&b' ')
            }),
            "include" | "sinclude" => match self.open(x) {
                Ok((name, reader)) => self.source(&name, reader, op == "sinclude"),
                Err(e) if op == "include" => self.file_error(x, e)?,
                _ => (),
            },
            "__file__" => {
                if let Some(f) = self.files.last() {
                    out = self.quoted(&f.name)
                }
            }
            "__line__" => {
                if let Some(f) = self.files.last() {
                    out = decimal(f.line)
                }
            }
            "__program__" => out = self.quoted(b"m4"),
            "m4exit" => {
                self.exit = true;
                self.status = int(x) as u8;
            }
            "errprint" => io::stderr().write_all(&args.join(&b' '))?,
            "incr" | "decr" => {
                out = decimal(int(x).wrapping_add(if op == "incr" { 1 } else { -1 }))
            }
            "eval" => {
                let base = if y.is_empty() { 10 } else { int(y) };
                match eval::evaluate(x).and_then(|n| eval::number(n, base, int(z))) {
                    Ok(v) => out = v,
                    Err(e) => self.diagnostic(&[e.as_bytes(), b": ", x].concat())?,
                }
            }
            "len" => out = decimal(x.len()),
            "index" => {
                out = if y.is_empty() {
                    vec![b'0']
                } else {
                    x.windows(y.len())
                        .position(|w| w == y)
                        .map(decimal)
                        .unwrap_or_else(|| b"-1".to_vec())
                }
            }
            "substr" => {
                let start = int(y) as usize;
                let len = if z.is_empty() {
                    x.len()
                } else {
                    int(z).max(0) as usize
                };
                if let Some(data) = x.get(start..) {
                    out.extend(&data[..len.min(data.len())])
                }
            }
            "translit" => out = strings::translit(x, y, z),
            "regexp" | "patsubst" => match strings::regex(op == "patsubst", x, y, args.get(2)) {
                Ok(v) => out = v,
                Err(msg) => self.diagnostic(msg.as_bytes())?,
            },
            "format" => match strings::format(x, args.get(1..).unwrap_or_default()) {
                Ok(v) => out = v,
                Err(e) => self.warn(e.as_bytes())?,
            },
            "traceon" | "traceoff" => {
                let on = op == "traceon";
                if args.is_empty() {
                    self.trace_all = on;
                    self.trace.clear()
                }
                for name in args {
                    if on {
                        self.trace.insert(name.clone());
                    } else {
                        self.trace.remove(name);
                    }
                }
            }
            "debugmode" => self.flags = x.to_vec(),
            "debugfile" => self.set_debug(x)?,
            "sysval" => out = decimal(self.sysval),
            "syscmd" | "esyscmd" => {
                self.out.flush()?;
                let mut cmd = std::process::Command::new("/bin/sh");
                cmd.arg("-c").arg(OsStr::from_bytes(x));
                let status = if op == "esyscmd" {
                    cmd.stderr(std::process::Stdio::inherit())
                        .output()
                        .map(|result| {
                            out = result.stdout;
                            result.status
                        })
                } else {
                    cmd.status()
                };
                self.sysval = status.ok().and_then(|s| s.code()).unwrap_or(127);
            }
            "maketemp" | "mkstemp" => {
                let Some(prefix) = x.strip_suffix(b"XXXXXX") else {
                    self.warn(b"invalid temporary file template")?;
                    return Ok(out);
                };
                use std::hash::{BuildHasher, RandomState};
                use std::os::unix::fs::OpenOptionsExt;
                let suffix = RandomState::new().hash_one(x) % 0x1000000;
                let path = [prefix, format!("{suffix:06x}").as_bytes()].concat();
                match std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(OsStr::from_bytes(&path))
                {
                    Ok(_) => out = path,
                    Err(e) => self.file_error(x, e)?,
                }
            }
            _ => return Err(io::Error::other("invalid builtin")),
        }
        Ok(out)
    }
    fn set_debug(&mut self, path: &[u8]) -> Result<()> {
        self.debug = if path.is_empty() {
            Box::new(io::stderr())
        } else {
            Box::new(std::fs::File::create(OsStr::from_bytes(path))?)
        };
        Ok(())
    }
    fn diagnostic(&mut self, msg: &[u8]) -> Result<()> {
        self.status = 1;
        io::stderr().write_all(&[self.location().as_slice(), msg, b"\n"].concat())
    }
    fn file_error(&mut self, path: &[u8], err: io::Error) -> Result<()> {
        self.status = 1;
        Self::report_file_error(&self.files, path, err)
    }
    fn report_file_error(files: &[Source], path: &[u8], err: io::Error) -> Result<()> {
        let msg = err.to_string();
        let msg = msg.split(" (os error").next().unwrap_or(&msg);
        io::stderr().write_all(
            &[
                Self::location_in(files).as_slice(),
                b"cannot open `",
                path,
                b"': ",
                msg.as_bytes(),
                b"\n",
            ]
            .concat(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreadable_include_resumes_at_the_caller() {
        for (op, status) in [("include", 1), ("sinclude", 0)] {
            let mut m = Processor::new(Vec::new(), false, false);
            m.process(b"stdin", format!("a\n{op}(`.')b\nc\n").as_bytes())
                .unwrap();
            assert_eq!(m.out, b"a\nb\nc\n");
            assert_eq!(m.status, status);
        }
    }

    #[test]
    fn rescanning_only_forwards_explicit_arguments() {
        let mut m = Processor::new(Vec::new(), false, false);
        m.process(
            b"stdin",
            b"define(`pair',`<$1,$2>')define(`name',`pair')name(`a,b',`\xff')",
        )
        .unwrap();
        assert_eq!(m.out, b"<,>");

        let mut m = Processor::new(Vec::new(), false, false);
        m.process(
            b"stdin",
            b"define(`pair',`<$1,$2>')define(`name',`pair($@)')name(`a,b',`\xff')",
        )
        .unwrap();
        assert_eq!(m.out, b"<a,b,\xff>");
    }

    #[test]
    fn diversion_is_literal_and_does_not_expand_twice() {
        let mut m = Processor::new(Vec::new(), false, false);
        m.process(
            b"stdin",
            b"divert(4)`answer'divert(0)define(`answer',42)undivert(4) answer",
        )
        .unwrap();
        assert_eq!(m.out, b"answer 42");
    }

    #[test]
    fn nesting_limit_stops_before_inner_evaluation() {
        let mut m = Processor::new(Vec::new(), false, false);
        m.limit = 2;
        assert!(m.process(b"stdin", b"incr(incr(incr(1)))").is_err());
    }
}
