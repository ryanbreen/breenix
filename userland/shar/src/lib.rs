//! shar(1): write files as a shell script that makes them again. `options`
//! reads the command line, `member` turns a file into lines of text, and
//! `script` writes the commands around them.
#![forbid(unsafe_code)]
mod member;
mod options;
mod script;

use bu_diag::Diagnostics;
use member::{Encoding, Form, Member, Shape, Storage};
use options::{Command, Fault, Files, Information, Request};
use script::{Archive, Event, Part};
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    io::{Read, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    process::ExitCode,
};

const DIAG: Diagnostics = Diagnostics("shar");

// shar(1), EXIT STATUS, and sysexits(3)'s EX_USAGE.
const DIRECTORY: u8 = 3;
const FAILED: u8 = 4;
const USAGE: u8 = 64;

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        return DIAG.error(e, FAILED);
    }
    let args: Vec<OsString> = argv.skip(1).collect();
    let mut command = match options::parse(&args) {
        Ok(Request::Write(command)) => command,
        Ok(Request::Tell(Information::Help)) => return DIAG.help(options::HELP, 0),
        Ok(Request::Tell(Information::Version)) => {
            return DIAG.version(env!("CARGO_PKG_VERSION"), 0)
        }
        Ok(Request::Tell(Information::Catalogs)) => return DIAG.help("/usr/share/locale\n", 0),
        Err(Fault(message, status)) => return DIAG.usage_os(&message, status),
    };
    let files = match &mut command.files {
        Files::Named(files) => std::mem::take(files),
        Files::Listed(list) => {
            let list = list.take();
            let text = match read_list(list.as_deref()) {
                Ok(text) => text,
                Err(e) => {
                    let name = list.unwrap_or_else(|| "standard input".into());
                    DIAG.plain_operand(&name, bu_diag::file_error(&e));
                    return USAGE.into();
                }
            };
            match options::listed(&text, &command) {
                Ok(files) => files,
                Err(Fault(message, status)) => return DIAG.usage_os(&message, status),
            }
        }
    };
    if files.is_empty() {
        return DIAG.usage("no input files", USAGE);
    }
    // --net-headers without --submitter.
    if command.style.submitter.as_deref() == Some(b"") {
        command.style.submitter = Some(sender());
    }
    write(&command, files)
}

/// The account and the host, as a mail address.
fn sender() -> Vec<u8> {
    let user = bu_acct::user_name(bu_sys::user_ids().1);
    let host = bu_sys::system_fields().map_or_else(|_| "localhost".into(), |[_, node, ..]| node);
    [&user[..], b"@", host.as_bytes()].concat()
}

fn read_list(list: Option<&OsStr>) -> io::Result<Vec<u8>> {
    let mut text = Vec::new();
    match list {
        Some(name) => fs::File::open(name)?.read_to_end(&mut text)?,
        None if bu_sys::isatty_fd(0) => 0,
        None => bu_sys::stdin()?.read_to_end(&mut text)?,
    };
    Ok(text)
}

struct Run<'a> {
    command: &'a Command,
    archive: Archive<'a>,
    /// The parts that are complete. None is written before every file is in
    /// the archive, so that a file that cannot be leaves nothing behind.
    parts: Vec<Part>,
    status: u8,
}

fn write(command: &Command, files: Vec<(OsString, Storage)>) -> ExitCode {
    let mut run = Run {
        command,
        archive: Archive::new(&command.style, command.limit),
        parts: Vec::new(),
        status: 0,
    };
    for (name, storage) in files {
        let path = PathBuf::from(&name);
        let inside = run.inside(&path);
        if let Err(e) = run.file(&path, &inside, storage, &mut Vec::new()) {
            return e;
        }
    }
    run.parts.push(run.archive.end());
    for part in &run.parts {
        if let Err(e) = put(command, part) {
            return e;
        }
    }
    if command.quiet && run.parts.len() > 1 {
        let _ = writeln!(io::stderr(), "Created {} files", run.parts.len());
    }
    run.status.into()
}

/// Write a finished part.
fn put(command: &Command, part: &Part) -> Result<(), ExitCode> {
    let Some(pattern) = &command.output else {
        return bu_diag::stdout(|out| out.write_all(&part.text))
            .map_err(|e| DIAG.finish(Err(e), FAILED));
    };
    let name = pattern.name(part.number);
    fs::write(&name, &part.text).map_err(|e| {
        DIAG.plain_operand(&name, bu_diag::file_error(&e));
        FAILED.into()
    })
}

impl Run<'_> {
    /// The name in the archive. A leading "./" says nothing there. --basename
    /// leaves out what comes before the operand's last name.
    fn inside(&self, path: &Path) -> PathBuf {
        let mut name = path;
        if self.command.base_names {
            name = path.file_name().map_or(Path::new(""), Path::new);
        }
        while let Ok(rest) = name.strip_prefix(".") {
            name = rest;
        }
        name.to_path_buf()
    }

    fn fault(&mut self, path: &Path, reason: &str, status: u8) {
        DIAG.plain_operand(path, reason);
        self.status = status;
    }

    /// Add a file, or the files in a directory: those that are not
    /// directories first. `above` has the directories that hold this one.
    fn file(
        &mut self,
        path: &Path,
        inside: &Path,
        storage: Storage,
        above: &mut Vec<(u64, u64)>,
    ) -> Result<(), ExitCode> {
        let meta = match fs::metadata(path) {
            Ok(meta) => meta,
            Err(e) => {
                // The reference's status is 0 all the same.
                DIAG.plain_operand(path, bu_diag::file_error(&e));
                return Ok(());
            }
        };
        if !meta.is_dir() {
            if !meta.is_file() {
                self.fault(path, "Not a regular file", FAILED);
                return Ok(());
            }
            return match fs::read(path) {
                Ok(data) => self.save(path, inside, &meta, &data, storage),
                Err(e) => {
                    self.fault(path, &bu_diag::file_error(&e), FAILED);
                    Ok(())
                }
            };
        }
        let identity = (meta.dev(), meta.ino());
        if above.contains(&identity) {
            self.fault(path, "Directory is inside itself", FAILED);
            return Ok(());
        }
        let entries = fs::read_dir(path).and_then(|entries| {
            entries
                .map(|e| Ok(e?.file_name()))
                .collect::<io::Result<Vec<_>>>()
        });
        let mut names = match entries {
            Ok(names) => names,
            Err(e) => {
                self.fault(path, &bu_diag::file_error(&e), DIRECTORY);
                return Ok(());
            }
        };
        names.sort();
        let (directories, files): (Vec<_>, Vec<_>) =
            names.into_iter().partition(|name| path.join(name).is_dir());
        above.push(identity);
        for name in files.iter().chain(&directories) {
            self.file(&path.join(name), &inside.join(name), storage, above)?;
        }
        above.pop();
        Ok(())
    }

    fn save(
        &mut self,
        path: &Path,
        inside: &Path,
        meta: &fs::Metadata,
        data: &[u8],
        storage: Storage,
    ) -> Result<(), ExitCode> {
        let command = self.command;
        let shape = Shape {
            delimiter: &command.delimiter,
            prefix: command.prefix,
        };
        let failed = |reason: &str| {
            DIAG.plain_operand(path, reason);
            ExitCode::from(FAILED)
        };
        let stored = |storage| {
            let name = inside.as_os_str().as_bytes().to_vec();
            Member::new(name, meta, data, storage, &shape)
                .map_err(|e| failed(&bu_diag::file_error(&e)))
        };
        let mut member = stored(storage)?;
        let mut reason = None;
        if storage.encoding == Encoding::Text && member.form == Form::Binary {
            if command.style.vanilla {
                return Err(failed(
                    "vanilla-operation cannot store a NUL or an unfinished last line",
                ));
            }
            reason = Some("uuencoded, because text cannot hold a NUL or an unfinished last line");
        }
        if !self.archive.holds(&member) && member.form == Form::Text && !command.style.vanilla {
            member = stored(Storage {
                encoding: Encoding::Binary,
                ..storage
            })?;
            reason = Some("uuencoded, because a line is too long for the size limit");
        }
        if !self.archive.holds(&member) {
            return Err(failed("does not fit in the size limit, even in pieces"));
        }
        if let Some(reason) = reason {
            DIAG.plain_operand(path, reason);
        }
        let parts = &mut self.parts;
        self.archive.add(&member, |event| {
            match event {
                Event::Saving if !command.quiet => {
                    // The reference calls a uuencoded file text as well.
                    let form = match member.form {
                        Form::Empty => "empty",
                        Form::Text | Form::Binary => "text",
                        Form::Packed(compactor) => compactor.stored(),
                    };
                    let path = path.as_os_str().as_bytes();
                    let line = [b"shar: Saving ", path, b" (", form.as_bytes(), b")\n"].concat();
                    let _ = io::stderr().write_all(&line);
                }
                Event::Saving => {}
                Event::Part(part, continues) => {
                    parts.push(part);
                    if let (false, Some(pattern)) = (command.quiet, &command.output) {
                        let verb = if continues { "Continuing" } else { "Starting" };
                        let name = pattern.name(parts.len() + 1);
                        let line = [verb.as_bytes(), b" file ", name.as_bytes(), b"\n"].concat();
                        let _ = io::stderr().write_all(&line);
                    }
                }
            }
            Ok(())
        })
    }
}
