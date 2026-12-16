use super::*;
use std::{
    ffi::OsString,
    os::unix::ffi::OsStringExt,
    process::{Command, Stdio},
};

pub(super) struct Exec {
    words: Vec<String>,
    local: bool,
    ask: bool,
    batch: bool,
    dir: Option<Rc<File>>,
    pending: Vec<OsString>,
    identities: Vec<(u64, u64)>,
    bytes: usize,
    budget: usize,
}
impl Exec {
    pub fn new(mut words: Vec<String>, local: bool, ask: bool, batch: bool) -> Result<Self> {
        if batch {
            words.pop();
            if words.iter().any(|w| w.contains("{}")) {
                return Err("Only one instance of {} is supported with -exec ... +".into());
            }
        }
        if words.is_empty() {
            return Err("missing argument to ‘-exec’".into());
        }
        if local {
            if words[0].contains("{}") {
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
            identities: vec![],
            bytes: 0,
            budget: 131072usize.saturating_sub(fixed),
        })
    }
    fn invoke(&self, args: &[OsString], s: &mut State) -> io::Result<bool> {
        s.out.flush()?;
        let mut cmd = Command::new(&args[0]);
        cmd.args(&args[1..]);
        let dir = self.dir.as_deref().unwrap_or(&s.origin);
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
                s.error(Path::new(&args[0]), e);
                Ok(false)
            }
        }
    }
    pub fn flush(&mut self, s: &mut State) -> io::Result<()> {
        if !self.pending.is_empty() {
            let mut args: Vec<_> = self.words.iter().map(OsString::from).collect();
            if let Some(dir) = &self.dir {
                for (name, expected) in self.pending.drain(..).zip(self.identities.drain(..)) {
                    let path = Path::new(&name);
                    let at = bu_sys::Entry {
                        parent: Some(dir),
                        name: path,
                    };
                    match at.status() {
                        Ok(st) if (st.st_dev, st.st_ino) == expected => args.push(name),
                        Ok(_) => s.error(path, io::Error::other("file changed before execution")),
                        Err(err) => s.error(path, err),
                    }
                }
            } else {
                args.append(&mut self.pending);
            }
            self.bytes = 0;
            if args.len() > self.words.len() {
                self.invoke(&args, s)?;
            }
        }
        Ok(())
    }
    pub fn run(&mut self, e: &Entry, s: &mut State) -> io::Result<bool> {
        let name = if self.local {
            e.checked()?;
            if !self
                .dir
                .as_ref()
                .is_some_and(|dir| Rc::ptr_eq(dir, e.parent))
            {
                self.flush(s)?;
                self.dir = Some(e.parent.clone());
            }
            Path::new(".").join(e.leaf).into_os_string()
        } else {
            e.path.as_os_str().to_owned()
        };
        if self.batch {
            if self.bytes + name.len() + 1 > self.budget {
                self.flush(s)?
            }
            self.bytes += name.len() + 1;
            self.pending.push(name);
            if self.local {
                self.identities.push(e.identity);
            }
            return Ok(true);
        }
        if self.ask {
            s.out.flush()?;
            eprint!("< {} ... {} > ? ", self.words[0], e.path.display());
            io::stderr().flush()?;
            let mut reply = String::new();
            io::stdin().read_line(&mut reply)?;
            if !reply.starts_with(['y', 'Y']) {
                return Ok(false);
            }
        }
        let args: Vec<_> = self
            .words
            .iter()
            .map(|w| {
                let mut bytes = vec![];
                for (i, part) in w.split("{}").enumerate() {
                    if i != 0 {
                        bytes.extend(name.as_bytes())
                    }
                    bytes.extend(part.as_bytes())
                }
                OsString::from_vec(bytes)
            })
            .collect();
        self.invoke(&args, s)
    }
}
