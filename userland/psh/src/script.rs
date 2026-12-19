//! Script files, read a block at a time. A command runs as soon as it is
//! complete, so the writer of a FIFO can wait for its answer.
use crate::{ast::Bytes, exec, redirect, shell::Shell};
use bu_sys::shell as sys;
use std::{
    ffi::OsStr,
    fs::File,
    io,
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
};

pub struct Script {
    /// Out of the way of the numbers that scripts use. The shell moves it if
    /// the script wants this one.
    pub fd: i32,
    /// What was read and not yet used.
    text: Bytes,
}

impl Script {
    pub fn open(path: &[u8]) -> io::Result<Self> {
        let file = File::open(OsStr::from_bytes(path))?;
        let fd = redirect::copy(file.as_raw_fd())?;
        Ok(Self {
            fd,
            text: Vec::new(),
        })
    }

    /// Read more text, and report whether there was any.
    fn fill(&mut self) -> io::Result<bool> {
        let mut block = [0; 4096];
        loop {
            match sys::read(self.fd, &mut block) {
                Ok(count) => {
                    self.text.extend(&block[..count]);
                    return Ok(count > 0);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }

    /// Whether the first line shows that this is not a script.
    pub fn is_binary(&mut self) -> io::Result<bool> {
        while !self.text.iter().any(|b| b"\0\n".contains(b)) && self.fill()? {}
        Ok(exec::is_binary(&self.text))
    }

    /// The next line with its newline, which the last one can lack.
    fn line(&mut self) -> io::Result<Option<Bytes>> {
        let mut seen = 0;
        loop {
            let end = self.text[seen..].iter().position(|&b| b == b'\n');
            if let Some(end) = end {
                let rest = self.text.split_off(seen + end + 1);
                return Ok(Some(std::mem::replace(&mut self.text, rest)));
            }
            seen = self.text.len();
            if !self.fill()? {
                let last = std::mem::take(&mut self.text);
                return Ok((!last.is_empty()).then_some(last));
            }
        }
    }
}

impl Drop for Script {
    fn drop(&mut self) {
        sys::close(self.fd);
    }
}

impl Shell {
    /// The next line of the innermost script.
    pub fn script_line(&mut self) -> io::Result<Option<Bytes>> {
        match self.scripts.last_mut() {
            Some(script) => script.line(),
            None => Ok(None),
        }
    }

    /// The descriptors that are the shell's own and that no script opened.
    pub fn own_descriptors(&mut self) -> impl Iterator<Item = &mut i32> {
        let copies = self
            .saved
            .iter_mut()
            .filter_map(|saved| saved.copy.as_mut());
        copies.chain(self.scripts.iter_mut().map(|script| &mut script.fd))
    }
}
