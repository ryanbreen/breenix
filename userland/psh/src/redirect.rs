//! Redirection, POSIX.1-2024 XCU 2.7. Each change is recorded, so the shell
//! can undo it after a built-in or compound command.
use crate::{
    ast::{Bytes, Redirect, Target},
    shell::{Flow, Opt, Saved, Shell, Unwind},
};
use bu_diag::file_error;
use bu_sys::shell as sys;
use std::{
    ffi::{CString, OsStr},
    fs::{self, File, OpenOptions},
    io::{self, Seek, Write},
    os::{
        fd::{AsFd, AsRawFd, IntoRawFd},
        unix::{ffi::OsStrExt, fs::FileTypeExt},
    },
};

/// A pipe holds this much without a reader.
const PIPE_ROOM: usize = 4096;

impl Shell {
    /// Apply redirections in order. False means that one failed and its error
    /// is written. The caller undoes them with `restore`.
    pub fn redirect(&mut self, redirects: &[Redirect]) -> Flow<bool> {
        for redirect in redirects {
            if !self.redirect_one(redirect)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn redirect_one(&mut self, redirect: &Redirect) -> Flow<bool> {
        let input = matches!(
            &redirect.target,
            Target::Read(_)
                | Target::ReadWrite(_)
                | Target::Here(_)
                | Target::Duplicate { output: false, .. }
        );
        let fd = redirect.fd.unwrap_or(if input { 0 } else { 1 });
        let opened = match &redirect.target {
            Target::Here(body) => {
                let text = match body.get() {
                    Some(word) => self.expand_text(word)?,
                    None => Vec::new(),
                };
                here_document(&text).map_err(|error| (b"here-document".to_vec(), error))
            }
            Target::Duplicate { word, .. } => {
                let name = self.expand_text(word)?;
                return Ok(self.duplicate(fd, &name));
            }
            Target::Read(word)
            | Target::Write { word, .. }
            | Target::Append(word)
            | Target::ReadWrite(word) => {
                let name = self.expand_text(word)?;
                loop {
                    match self.open(&redirect.target, &name) {
                        // Opening a FIFO can wait for a long time.
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                            let user = self.interactive && self.traps.interrupting().is_some();
                            if user || self.traps.ending().is_some() {
                                self.run_traps()?;
                            }
                            if user {
                                return Err(Unwind::Interrupt);
                            }
                        }
                        result => break result.map_err(|error| (name, error)),
                    }
                }
            }
        };
        match opened {
            Ok(file) => {
                let from = file.into_raw_fd();
                // The file can open on the very number it is meant for.
                let done = if from == fd {
                    self.saved.push(Saved { fd, copy: None });
                    sys::replace(from, fd)
                } else {
                    let done = self.save(fd).and_then(|()| sys::replace(from, fd));
                    sys::close(from);
                    done
                };
                Ok(self.report(fd, done))
            }
            Err((name, error)) => {
                let reason = if error.get_ref().is_some() {
                    error.to_string()
                } else {
                    file_error(&error)
                };
                self.error_about(&name, &reason);
                Ok(false)
            }
        }
    }

    fn report(&self, fd: i32, result: io::Result<()>) -> bool {
        if let Err(error) = &result {
            self.error_about(fd.to_string().as_bytes(), &file_error(error));
        }
        result.is_ok()
    }

    fn open(&self, target: &Target, name: &[u8]) -> io::Result<File> {
        use sys::{O_APPEND, O_CREAT, O_EXCL, O_RDONLY, O_RDWR, O_TRUNC, O_WRONLY};
        // A name has no NUL, because the input drops them.
        let path = CString::new(name)?;
        let open = |flags| sys::open(&path, flags).map(File::from);
        match target {
            Target::Read(_) => open(O_RDONLY),
            Target::Append(_) => open(O_WRONLY | O_APPEND | O_CREAT),
            Target::ReadWrite(_) => open(O_RDWR | O_CREAT),
            Target::Write { clobber, .. } if !clobber && self.option(Opt::NoClobber) => {
                // Only a regular file is protected, and only if it exists.
                match open(O_WRONLY | O_CREAT | O_EXCL) {
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    result => return result,
                }
                let regular = fs::metadata(OsStr::from_bytes(name)).map_or(true, |m| {
                    let kind = m.file_type();
                    !(kind.is_char_device()
                        || kind.is_block_device()
                        || kind.is_fifo()
                        || kind.is_socket()
                        || kind.is_dir())
                });
                if regular {
                    return Err(io::Error::other("cannot overwrite existing file"));
                }
                open(O_WRONLY)
            }
            _ => open(O_WRONLY | O_CREAT | O_TRUNC),
        }
    }

    /// Make a descriptor a copy of the one that `name` gives, or close it.
    pub fn duplicate(&mut self, fd: i32, name: &[u8]) -> bool {
        if name == b"-" {
            let saved = self.save(fd);
            if saved.is_ok() {
                sys::close(fd);
            }
            return self.report(fd, saved);
        }
        let number = std::str::from_utf8(name)
            .ok()
            .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|s| s.parse::<i32>().ok());
        let Some(from) = number else {
            self.error_about(name, "ambiguous redirect");
            return false;
        };
        // To a script, the numbers of our own descriptors are closed.
        let terminal = self.terminal.file.as_ref().map(File::as_raw_fd);
        let open = if terminal == Some(from) || self.own_descriptors().any(|own| *own == from) {
            const EBADF: i32 = 9;
            Err(io::Error::from_raw_os_error(EBADF))
        } else {
            sys::access(from)
        };
        if let Err(error) = open {
            self.error_about(name, &file_error(&error));
            return false;
        }
        if from == fd {
            return true;
        }
        let done = self.save(fd).and_then(|()| sys::replace(from, fd));
        self.report(fd, done)
    }

    /// Copy a descriptor before it changes.
    fn save(&mut self, fd: i32) -> io::Result<()> {
        // A script can name a number that the shell uses itself.
        if let Some(file) = &mut self.terminal.file {
            if file.as_raw_fd() == fd {
                *file = sys::duplicate_owned(file.as_fd())?.into();
            }
        }
        for own in self.own_descriptors().filter(|own| **own == fd) {
            *own = copy(fd)?;
            sys::close(fd);
        }
        let copy = match sys::access(fd) {
            Ok(_) => Some(copy(fd)?),
            Err(_) => None,
        };
        self.saved.push(Saved { fd, copy });
        Ok(())
    }

    /// Undo the redirections made since `scope`, the newest first.
    pub fn restore(&mut self, scope: usize) {
        while self.saved.len() > scope {
            let Some(saved) = self.saved.pop() else { break };
            match saved.copy {
                Some(copy) => {
                    let _ = sys::replace(copy, saved.fd);
                    sys::close(copy);
                }
                None => sys::close(saved.fd),
            }
        }
    }

    /// Make the redirections since `scope` permanent, for `exec`.
    pub fn keep(&mut self, scope: usize) {
        for saved in self.saved.drain(scope..) {
            if let Some(copy) = saved.copy {
                sys::close(copy);
            }
        }
    }
}

/// Copy an open descriptor out of the script's way.
pub fn copy(fd: i32) -> io::Result<i32> {
    // A low `ulimit -n` can leave only the script's own numbers.
    sys::duplicate(fd, sys::FIRST_COPY).or_else(|_| sys::duplicate(fd, 3))
}

/// A descriptor that reads the text.
fn here_document(text: &Bytes) -> io::Result<File> {
    if text.len() <= PIPE_ROOM {
        let (reader, mut writer) = io::pipe()?;
        writer.write_all(text)?;
        return Ok(File::from(std::os::fd::OwnedFd::from(reader)));
    }
    let directory = std::env::temp_dir();
    for attempt in 0.. {
        let name = format!("psh-here-{}-{attempt}", std::process::id());
        let path = directory.join(name);
        let mut options = OpenOptions::new();
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = match options.read(true).write(true).create_new(true).open(&path) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            result => result?,
        };
        // The name goes away at once, and the descriptor keeps the file.
        fs::remove_file(&path)?;
        file.write_all(text)?;
        file.rewind()?;
        return Ok(file);
    }
    unreachable!("the loop only ends by returning")
}
