use super::*;
use std::{
    ffi::OsString,
    os::unix::ffi::OsStringExt,
    process::{Command, Stdio},
};

pub(super) struct Exec {
    words: Vec<OsString>,
    local: bool,
    ask: bool,
    batch: bool,
    dir: Option<Rc<File>>,
    pending: Vec<OsString>,
    bytes: usize,
    budget: usize,
}
impl Exec {
    pub fn new(mut words: Vec<OsString>, local: bool, ask: bool, batch: bool) -> Result<Self> {
        if batch {
            words.pop();
            if words
                .iter()
                .any(|w| w.as_bytes().windows(2).any(|w| w == b"{}"))
            {
                return Err("Only one instance of {} is supported with -exec ... +".into());
            }
        }
        if words.is_empty() {
            return Err("missing argument to ‘-exec’".into());
        }
        if local {
            if words[0] != "{}" && words[0].as_bytes().windows(2).any(|w| w == b"{}") {
                return Err("The command name in -execdir may not contain ‘{}’".into());
            }
            if env::var_os("PATH").is_some_and(|p| env::split_paths(&p).any(|x| !x.is_absolute())) {
                return Err("The PATH environment variable contains a relative directory, which is insecure in combination with the -execdir action of find.".into());
            }
        }
        let fixed: usize = words.iter().map(|w| w.len() + 1).sum();
        Ok(Self {
            words,
            local,
            ask,
            batch,
            dir: None,
            pending: vec![],
            bytes: 0,
            budget: 131072usize.saturating_sub(fixed),
        })
    }
    fn invoke(&self, args: &[OsString], s: &mut State) -> io::Result<bool> {
        s.out.flush()?;
        if s.plan.trace("exec") {
            eprintln!(
                "exec: {} ({} arguments)",
                args[0].as_bytes().diagnostic(),
                args.len()
            );
        }
        let mut cmd = Command::new(&args[0]);
        cmd.args(&args[1..]);
        let dir = match self.dir.as_deref() {
            Some(dir) => dir,
            None => s.origin()?,
        };
        bu_sys::child_directory(&mut cmd, dir.try_clone()?);
        if self.ask {
            cmd.stdin(Stdio::null());
        }
        match cmd.status() {
            Ok(status) => {
                if self.batch && !status.success() {
                    s.failed = true
                }
                Ok(status.success())
            }
            Err(e) => {
                eprintln!(
                    "find: ‘{}’: {}",
                    args[0].as_bytes().diagnostic(),
                    bu_diag::file_error(&e)
                );
                s.failed |= self.batch;
                Ok(false)
            }
        }
    }
    pub fn flush(&mut self, s: &mut State) -> io::Result<()> {
        if !self.pending.is_empty() {
            let mut args: Vec<_> = self.words.clone();
            args.append(&mut self.pending);
            self.bytes = 0;
            self.invoke(&args, s)?;
        }
        Ok(())
    }
    pub fn run(&mut self, e: &Entry, s: &mut State) -> io::Result<bool> {
        let name = if self.local {
            if !self
                .dir
                .as_ref()
                .is_some_and(|dir| Rc::ptr_eq(dir, e.parent))
            {
                self.flush(s)?;
                self.dir = Some(e.parent.clone());
            }
            Path::new(".").join(e.display_leaf()).into_os_string()
        } else {
            e.path.as_os_str().to_owned()
        };
        if self.batch {
            if self.bytes + name.len() + 1 > self.budget {
                self.flush(s)?
            }
            self.bytes += name.len() + 1;
            self.pending.push(name);
            return Ok(true);
        }
        if self.ask {
            s.out.flush()?;
            let mut err = io::stderr().lock();
            err.write_all(b"< ")?;
            err.write_all(self.words[0].as_bytes())?;
            err.write_all(b" ... ")?;
            err.write_all(e.path.as_os_str().as_bytes())?;
            err.write_all(b" > ? ")?;
            err.flush()?;
            let mut reply = Vec::new();
            io::stdin().lock().read_until(b'\n', &mut reply)?;
            if !matches!(reply.first(), Some(b'y' | b'Y')) {
                return Ok(false);
            }
        }
        let args: Vec<_> = self
            .words
            .iter()
            .map(|w| {
                let mut bytes = vec![];
                let mut rest = w.as_bytes();
                while let Some(i) = rest.windows(2).position(|part| part == b"{}") {
                    bytes.extend_from_slice(&rest[..i]);
                    bytes.extend_from_slice(name.as_bytes());
                    rest = &rest[i + 2..];
                }
                bytes.extend_from_slice(rest);
                OsString::from_vec(bytes)
            })
            .collect();
        self.invoke(&args, s)
    }
}
