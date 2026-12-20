//! visudo(8): edit the sudoers file under a lock, and install it only when it
//! parses. Written from the manual. The policy is judged as a whole, with the
//! edited copies in the place of the files they will replace.
#![forbid(unsafe_code)]
use bu_login::input::Held;
use bu_opt::{Arg, Spec};
use bu_sudoers::{Defaults, Error, Policy, POLICY};
use bu_sys::{
    handlers::caught,
    signal::{self, Sigaction, SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIG_IGN},
};
use libbreenix::accounts::policy;
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, Permissions},
    io::{self, Write},
    os::{
        fd::AsFd,
        unix::{
            ffi::OsStrExt,
            fs::{fchown, MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

const NAME: &str = "visudo";
/// The default mode of a policy file.
const MODE: u32 = 0o440;
const HELP: &str = "\
Usage: visudo [OPTION]... [[-f] FILE]
Edit the sudo policy, /etc/sudoers or FILE, and install it if it has no errors.

  -c, --check                  only check the policy; FILE - is standard input
  -f, --file=FILE              use FILE as the policy
  -I, --no-includes            do not edit the files that the policy includes
  -O, --owner                  set the owner and the group to root, or check
                                 them; the default without FILE
  -P, --perms                  set the mode to 0440, or check it; the default
                                 without FILE
  -q, --quiet                  with -c, print no details
  -s, --strict                 treat alias problems as errors, as is always done
  -h, --help                   show this help and exit
  -V, --version                show version information and exit

The editor is the one SUDO_EDITOR, VISUAL, or EDITOR names, or else the first
one in the policy's editor setting. After an error, answer e to edit again, x
to leave without changes, or Q to install the policy anyway.
";
const SPECS: &[Spec] = &[
    Spec::new("check", Some('c'), Arg::Flag),
    Spec::new("file", Some('f'), Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("no-includes", Some('I'), Arg::Flag),
    Spec::new("owner", Some('O'), Arg::Flag),
    Spec::new("perms", Some('P'), Arg::Flag),
    Spec::new("quiet", Some('q'), Arg::Flag),
    Spec::new("strict", Some('s'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

/// One line on standard error, with the operands' own bytes.
fn say(parts: &[&[u8]]) {
    let line = [b"visudo: ", &parts.concat()[..], b"\n"].concat();
    let _ = io::stderr().lock().write_all(&line);
}
fn fail(parts: &[&[u8]]) -> u8 {
    say(parts);
    1
}
/// `FILE: REASON`.
fn failed(path: &Path) -> impl Fn(io::Error) -> u8 + '_ {
    move |e| {
        fail(&[
            path.as_os_str().as_bytes(),
            b": ",
            bu_diag::file_error(&e).as_bytes(),
        ])
    }
}

/// Why an edit ended early.
enum Stop {
    /// The exit status, after a message.
    Status(u8),
    /// A signal from `Signals::ENDING`, raised again once visudo has removed
    /// what it made.
    Signal(i32),
}
impl From<u8> for Stop {
    fn from(status: u8) -> Self {
        Self::Status(status)
    }
}

/// The signals that end an edit. Each is counted instead, so that visudo can
/// remove its own files and put back what it installed before it ends by
/// that signal. One that was ignored at the start stays ignored.
struct Signals {
    _held: Held,
    /// Each counted signal and its count when it was last looked at.
    seen: Vec<(i32, u32)>,
}
impl Signals {
    const ENDING: [i32; 4] = [SIGHUP, SIGINT, SIGQUIT, SIGTERM];

    fn hold() -> io::Result<Self> {
        let mut wanted = Vec::new();
        for sig in Self::ENDING {
            let mut now = Sigaction::default();
            signal::sigaction(sig, None, Some(&mut now))?;
            if now.handler != SIG_IGN {
                wanted.push(sig);
            }
        }
        let held = Held::set(&wanted, Sigaction::counted())?;
        let seen = wanted.iter().map(|&sig| (sig, caught(sig))).collect();
        Ok(Self { _held: held, seen })
    }

    fn check(&self) -> Result<(), Stop> {
        match self.seen.iter().find(|&&(sig, count)| caught(sig) != count) {
            Some(&(sig, _)) => Err(Stop::Signal(sig)),
            None => Ok(()),
        }
    }

    /// The terminal's keys signal the editor and visudo alike. Those that
    /// arrived while the editor ran were the editor's to handle. A caught
    /// signal is back at its default in the editor.
    fn forget_keys(&mut self) {
        for (sig, count) in &mut self.seen {
            if matches!(*sig, SIGINT | SIGQUIT) {
                *count = caught(*sig);
            }
        }
    }

    /// End by the signal, now that its default action is back.
    fn raise(self, sig: i32) {
        drop(self);
        let _ = signal::kill(std::process::id() as i32, sig);
    }
}

struct Options {
    /// The policy, as the caller named it.
    path: PathBuf,
    default: bool,
    owner: bool,
    mode: bool,
    includes: bool,
    quiet: bool,
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let diag = bu_diag::Diagnostics(NAME);
    let parsed = match bu_opt::getopt_native(SPECS, &args) {
        Ok(parsed) => parsed,
        Err(why) => return diag.usage_os(&why, 1),
    };
    let has = |name| parsed.options.iter().any(|option| option.name == name);
    if has("help") {
        return diag.report_help(HELP, 0);
    }
    if has("version") {
        return diag.report_version(env!("CARGO_PKG_VERSION"), 0);
    }
    let option = parsed.options.iter().filter(|o| o.name == "file");
    let mut files = option
        .filter_map(|o| o.value)
        .chain(parsed.operands.iter().copied());
    let file = files.next();
    if let Some(extra) = files.next() {
        let why = [b"extra operand '", extra.as_bytes(), b"'"].concat();
        return diag.usage_os(OsStr::from_bytes(&why), 1);
    }
    let check = has("check");
    let stdin = check && file == Some(OsStr::new("-"));
    let path = match file {
        _ if stdin => "stdin".into(),
        None => PathBuf::from(POLICY),
        Some(file) => PathBuf::from(file),
    };
    let options = Options {
        path,
        default: file.is_none(),
        owner: file.is_none() || has("owner"),
        mode: file.is_none() || has("perms"),
        includes: !has("no-includes"),
        quiet: has("quiet"),
    };
    let done = if check {
        options.check(stdin)
    } else {
        options.edit()
    };
    done.map_or_else(|status| status, |()| 0).into()
}

fn host() -> Vec<u8> {
    bu_sys::system_fields().map_or_else(|_| Vec::new(), |fields| fields[1].as_bytes().to_vec())
}
/// Standard input, up to the size of any other policy file.
fn standard_input() -> Result<Vec<u8>, String> {
    let file = io::stdin().as_fd().try_clone_to_owned();
    bu_sudoers::bounded(file.map_err(|e| format!(": {e}"))?.into())
}
fn read(path: &Path) -> Result<Vec<u8>, String> {
    let failed = |e: io::Error| format!(": {}", bu_diag::file_error(&e));
    if !fs::metadata(path).map_err(failed)?.is_file() {
        return Err(" is not a regular file".into());
    }
    bu_sudoers::bounded(File::open(path).map_err(failed)?)
}

impl Options {
    fn report(&self, errors: &[Error]) {
        for error in errors {
            if !self.quiet {
                say(&[&error.bytes()]);
            }
        }
    }

    fn check(&self, stdin: bool) -> Result<(), u8> {
        let mut unsafe_files = Vec::new();
        let loaded = bu_sudoers::load(&self.path, &host(), &mut |path, directory| {
            let main = path == self.path;
            if stdin && main {
                return standard_input();
            }
            if self.default && main {
                if let Some(text) = policy::unmigrated(Path::new("/")) {
                    return Ok(text.into_bytes());
                }
            }
            // What sudo refuses is an error here even when the text is good.
            if self.owner && self.mode {
                bu_sudoers::trusted(path, directory)?;
            }
            if directory {
                return Ok(Vec::new());
            }
            let bytes = read(path)?;
            if let Ok(meta) = fs::metadata(path) {
                if self.owner && (meta.uid(), meta.gid()) != (0, 0) {
                    unsafe_files
                        .push((path.to_owned(), "wrong owner (uid, gid), should be (0, 0)"));
                }
                if self.mode && main && meta.mode() & 0o7777 != MODE {
                    unsafe_files.push((path.to_owned(), "bad permissions, should be mode 0440"));
                }
            }
            Ok(bytes)
        });
        let files = match loaded {
            Ok(policy) => policy.files,
            Err((_, errors)) => {
                self.report(&errors);
                return Err(1);
            }
        };
        for (path, why) in &unsafe_files {
            if !self.quiet {
                say(&[path.as_os_str().as_bytes(), b": ", why.as_bytes()]);
            }
        }
        if !unsafe_files.is_empty() {
            return Err(1);
        }
        if self.quiet {
            return Ok(());
        }
        bu_io::stdout(|out| {
            files.iter().try_for_each(|file| {
                out.write_all(file.path.as_os_str().as_bytes())?;
                out.write_all(b": parsed OK\n")
            })
        })
        .map_err(|e| fail(&[b"write error: ", bu_diag::file_error(&e).as_bytes()]))
    }

    /// Load the policy with the edited copies in place. `strict` also refuses
    /// the owners and modes that sudo refuses. A copy gets the right ones when
    /// it is installed.
    fn load(
        &self,
        drafts: &[Draft],
        strict: bool,
    ) -> Result<Policy, (Vec<bu_sudoers::File>, Vec<Error>)> {
        let strict = strict && self.owner && self.mode;
        bu_sudoers::load(&self.path, &host(), &mut |path, directory| match drafts
            .iter()
            .find(|draft| draft.path == real(path))
        {
            Some(draft) => read(&draft.temp),
            None if strict => bu_sudoers::trusted(path, directory),
            None if directory => Ok(Vec::new()),
            None => read(path),
        })
    }

    fn edit(&self) -> Result<(), u8> {
        if self.default {
            policy::migrate(Path::new("/"))
                .map_err(|why| fail(&[why.as_bytes(), b"; repair or remove it first"]))?;
        }
        let mut signals = Signals::hold().map_err(failed(&self.path))?;
        // The drafts are gone, and the installed files put back, when this
        // returns.
        match self.edit_held(&mut signals) {
            Ok(()) => Ok(()),
            Err(Stop::Status(status)) => Err(status),
            Err(Stop::Signal(sig)) => {
                signals.raise(sig);
                Err(1)
            }
        }
    }

    fn edit_held(&self, signals: &mut Signals) -> Result<(), Stop> {
        let mut drafts = vec![Draft::open(&self.path)?];
        // The first look finds the files to edit, and those with errors.
        let (defaults, files, errors) = match self.load(&drafts, false) {
            Ok(policy) => (policy.defaults, policy.files, Vec::new()),
            Err((files, errors)) => (Defaults::default(), files, errors),
        };
        let editor = Editor::choose(&defaults)?;
        let broken = |path: &Path| {
            let own = errors.iter().filter(|e| real(&e.file) == path);
            own.filter_map(|e| e.at).map(|at| at.0).next()
        };
        for file in &files[1.min(files.len())..] {
            let path = real(&file.path);
            let wanted = self.includes && !file.directory || broken(&path).is_some();
            if wanted && !drafts.iter().any(|draft| draft.path == path) {
                drafts.push(Draft::open(&file.path)?);
            }
        }
        for draft in &mut drafts {
            draft.edit(&editor, broken(&draft.path), signals)?;
        }
        while let Err((_, errors)) = self.load(&drafts, true) {
            self.report(&errors);
            match question(signals)? {
                b'x' => return Ok(()),
                b'Q' => break,
                _ => {}
            }
            let mut edited = Vec::new();
            for error in &errors {
                let line = error.at.map(|at| at.0);
                // A file that cannot be read is named by one that can.
                let path = if line.is_some() {
                    &error.file
                } else {
                    &self.path
                };
                let file = real(path);
                if edited.contains(&file) {
                    continue;
                }
                let known = drafts.iter().position(|draft| draft.path == file);
                edited.push(file);
                let index = match known {
                    Some(index) => index,
                    None => {
                        drafts.push(Draft::open(path)?);
                        drafts.len() - 1
                    }
                };
                drafts[index].edit(&editor, line, signals)?;
            }
        }
        // A signal during the installation puts back what it installed.
        for index in 0..=drafts.len() {
            let done = signals.check().and_then(|()| match drafts.get_mut(index) {
                Some(draft) => draft.install(self).map_err(Stop::from),
                None => Ok(()),
            });
            if let Err(stop) = done {
                // restore skips a draft that was not installed.
                for draft in drafts.iter_mut().rev() {
                    draft.restore();
                }
                return Err(stop);
            }
        }
        Ok(())
    }
}

/// "What now?" The answer is `e`, `x`, or `Q`.
fn question(signals: &Signals) -> Result<u8, Stop> {
    // A signal can arrive between its check and the read. Waiting for input
    // a tenth of a second at a time bounds how long it goes unseen.
    const SLICE_MS: i32 = 100;
    let stdin = io::stdin();
    loop {
        let _ = io::stderr().lock().write_all(b"What now? ");
        // Unbuffered, so that what is typed ahead reaches the editor.
        let mut answer = Vec::new();
        while !answer.ends_with(b"\n") && answer.len() < 256 {
            signals.check()?;
            match bu_sys::terminal::poll_inputs(&[stdin.as_fd()], SLICE_MS) {
                Ok(ready) if ready.first() == Some(&true) => {}
                Err(e) if e.kind() != io::ErrorKind::Interrupted => return Ok(b'x'),
                _ => continue,
            }
            let mut byte = [0];
            match bu_sys::shell::read(0, &mut byte) {
                Ok(1) => answer.push(byte[0]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                // The end of the input is an x.
                _ => return Ok(b'x'),
            }
        }
        match answer[..] {
            [answer @ (b'e' | b'x' | b'Q'), b'\n'] => return Ok(answer),
            _ => {
                let _ = io::stderr().lock().write_all(
                    b"Options are:\n  e -- edit the policy again\n  x -- leave without changes\n  \
                      Q -- install the policy anyway (DANGER!)\n",
                );
            }
        }
    }
}

struct Editor {
    path: PathBuf,
    args: Vec<OsString>,
}
impl Editor {
    fn choose(defaults: &Defaults) -> Result<Self, u8> {
        let program = |path: &Path| {
            fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        };
        let listed: Vec<PathBuf> = defaults
            .editor
            .split(|&b| b == b':')
            .map(|path| OsStr::from_bytes(path).into())
            .collect();
        let wanted = ["SUDO_EDITOR", "VISUAL", "EDITOR"]
            .iter()
            .filter_map(std::env::var_os)
            .find(|value| !value.is_empty());
        if let Some(wanted) = wanted {
            let mut words = wanted
                .as_bytes()
                .split(|b| b.is_ascii_whitespace())
                .filter(|word| !word.is_empty())
                .map(|word| OsStr::from_bytes(word).to_owned());
            let word = words.next().unwrap_or_default();
            let search = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
            let found = if word.as_bytes().contains(&b'/') {
                Some(PathBuf::from(&word)).filter(|path| program(path))
            } else {
                std::env::split_paths(&search)
                    .map(|dir| dir.join(&word))
                    .find(|path| program(path))
            };
            match found {
                Some(path) if defaults.env_editor || listed.contains(&path) => {
                    return Ok(Self {
                        path,
                        args: words.collect(),
                    });
                }
                None if defaults.env_editor => {
                    return Err(fail(&[
                        b"specified editor (",
                        word.as_bytes(),
                        b") doesn't exist",
                    ]));
                }
                _ => {}
            }
        }
        let path = listed.into_iter().find(|path| program(path));
        path.map(|path| Self {
            path,
            args: Vec::new(),
        })
        .ok_or_else(|| fail(&[b"no editor found (editor path = ", &defaults.editor, b")"]))
    }
}

/// One policy file and the copy that the editor changes.
struct Draft {
    /// The policy's name for the file.
    name: PathBuf,
    /// The file itself, without links, so that its other names find this
    /// draft.
    path: PathBuf,
    temp: PathBuf,
    /// Keep both files open for their locks and identities.
    old: Option<(Vec<u8>, fs::Metadata, File)>,
    /// The draft that visudo created, or the editor's replacement for it.
    file: File,
    backup: Option<PathBuf>,
    installed: bool,
}

/// The file that a name leads to. One that does not exist is itself.
fn real(path: &Path) -> PathBuf {
    fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_owned())
}

fn still_here(path: &Path, file: &File) -> bool {
    match (fs::symlink_metadata(path), file.metadata()) {
        (Ok(now), Ok(held)) => (now.dev(), now.ino()) == (held.dev(), held.ino()),
        _ => false,
    }
}

fn busy(name: &Path) -> u8 {
    let name = if name == Path::new(POLICY) {
        &b"sudoers file"[..]
    } else {
        name.as_os_str().as_bytes()
    };
    fail(&[name, b" busy, try again later."])
}

/// Lock an open file that is still at this path.
fn lock(path: &Path, name: &Path, file: &File) -> Result<(), u8> {
    bu_sys::lock_exclusive(file.as_fd()).map_err(|e| match e.kind() {
        io::ErrorKind::WouldBlock => busy(name),
        _ => failed(path)(e),
    })?;
    // Another visudo may have replaced the file between the open and the lock.
    if !still_here(path, file) {
        return Err(busy(name));
    }
    Ok(())
}

/// Whether another visudo holds the draft at this path. The open is read
/// only, and does not wait for a writer.
fn in_use(path: &Path) -> bool {
    let flags = bu_sys::OpenFlags::NOFOLLOW | bu_sys::OpenFlags::NONBLOCK;
    File::options()
        .read(true)
        .custom_flags(flags as i32)
        .open(path)
        .is_ok_and(|file| {
            bu_sys::lock_exclusive(file.as_fd())
                .is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock)
        })
}

/// The draft's name as the policy's name was given, when the two are in the
/// same directory. Otherwise its full name.
fn shown(name: &Path, temp: &Path) -> PathBuf {
    let dir = name.parent().filter(|dir| !dir.as_os_str().is_empty());
    match temp.file_name() {
        Some(file) if temp.parent() == Some(&real(dir.unwrap_or(Path::new(".")))) => {
            name.with_file_name(file)
        }
        _ => temp.to_owned(),
    }
}

impl Draft {
    fn open(name: &Path) -> Result<Self, u8> {
        // The rename at the end must not replace a link with a file.
        let path = real(name);
        let mut old = None;
        match File::open(&path) {
            Ok(file) => {
                lock(&path, name, &file)?;
                // The text is the locked file's, read through its descriptor.
                let meta = file.metadata().map_err(failed(name))?;
                let bytes = match file.try_clone() {
                    _ if !meta.is_file() => Err(" is not a regular file".into()),
                    Ok(copy) => bu_sudoers::bounded(copy),
                    Err(e) => Err(format!(": {}", bu_diag::file_error(&e))),
                }
                .map_err(|why| fail(&[name.as_os_str().as_bytes(), why.as_bytes()]))?;
                old = Some((bytes, meta, file));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(failed(name)(e)),
        }
        let mut temp = path.clone().into_os_string();
        temp.push(".tmp");
        let temp = PathBuf::from(temp);
        // An unlocked draft may contain an interrupted edit. Only exclusive
        // creation gives this run a file it can write and clean up.
        let file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(bu_sys::OpenFlags::NOFOLLOW as i32)
            .open(&temp)
            .map_err(|e| {
                // A new file has no original to lock, only its draft.
                if e.kind() == io::ErrorKind::AlreadyExists && in_use(&temp) {
                    return busy(name);
                }
                failed(&shown(name, &temp))(e)
            })?;
        let mut draft = Self {
            name: name.to_owned(),
            path,
            temp,
            old,
            file,
            backup: None,
            installed: false,
        };
        lock(&draft.temp, &draft.temp, &draft.file)?;
        draft
            .file
            .set_permissions(Permissions::from_mode(0o600))
            .map_err(failed(&draft.temp))?;
        if let Some((bytes, ..)) = &draft.old {
            draft.file.write_all(bytes).map_err(failed(&draft.temp))?;
        }
        Ok(draft)
    }

    fn edit(
        &mut self,
        editor: &Editor,
        line: Option<usize>,
        signals: &mut Signals,
    ) -> Result<(), Stop> {
        signals.check()?;
        self.check_copy()?;
        let mut command = Command::new(&editor.path);
        command.args(&editor.args);
        if let Some(line) = line {
            command.arg(format!("+{line}"));
        }
        command.arg(&self.temp);
        let status = command.status().map_err(failed(&editor.path))?;
        signals.forget_keys();
        // However the editor ended, and whatever signal came while it ran,
        // what it saved goes when the draft would.
        let taken = self.take_replacement();
        signals.check()?;
        if !status.success() {
            let name = editor.path.as_os_str().as_bytes();
            return Err(fail(&[
                b"editor (",
                name,
                b") failed, ",
                self.name.as_os_str().as_bytes(),
                b" unchanged",
            ])
            .into());
        }
        taken?;
        self.check_copy()?;
        let text = read(&self.temp)
            .map_err(|why| fail(&[self.temp.as_os_str().as_bytes(), why.as_bytes()]))?;
        if text.is_empty() && self.old.as_ref().is_some_and(|(old, ..)| !old.is_empty()) {
            let name = self.name.as_os_str().as_bytes();
            return Err(fail(&[b"the edited copy is empty, ", name, b" unchanged"]).into());
        }
        Ok(())
    }

    /// Editors such as vi save by rename. The new file is taken over while
    /// the file that was opened is a regular file with the draft's owner and
    /// a single name. visudo refused to start with a draft in place, so it is
    /// this run's draft and goes when the draft would. Anything else at the
    /// draft's name stays as it is.
    fn take_replacement(&mut self) -> Result<(), u8> {
        if still_here(&self.temp, &self.file) {
            return Ok(());
        }
        let error = failed(&self.temp);
        // Neither a link nor a device is followed or waited on.
        let flags = bu_sys::OpenFlags::NOFOLLOW | bu_sys::OpenFlags::NONBLOCK;
        let file = File::options()
            .read(true)
            .write(true)
            .custom_flags(flags as i32)
            .open(&self.temp)
            .map_err(&error)?;
        // What is judged is the file that was opened, not the name.
        let meta = file.metadata().map_err(&error)?;
        if !meta.is_file()
            || meta.nlink() != 1
            || meta.uid() != self.file.metadata().map_err(&error)?.uid()
        {
            return Err(fail(&[
                self.temp.as_os_str().as_bytes(),
                b": unsafe replacement",
            ]));
        }
        lock(&self.temp, &self.temp, &file)?;
        self.file = file;
        Ok(())
    }

    fn check_copy(&self) -> Result<(), u8> {
        if !still_here(&self.temp, &self.file)
            || self.file.metadata().map_err(failed(&self.temp))?.nlink() != 1
        {
            return Err(fail(&[
                self.temp.as_os_str().as_bytes(),
                b": draft changed",
            ]));
        }
        Ok(())
    }

    /// Put the copy in the file's place, complete and on disk.
    fn install(&mut self, options: &Options) -> Result<(), u8> {
        self.check_copy()?;
        let text = read(&self.temp)
            .map_err(|why| fail(&[self.temp.as_os_str().as_bytes(), why.as_bytes()]))?;
        let error = failed(&self.name);
        let (mut uid, mut gid, mut mode) = (None, None, MODE);
        match &self.old {
            Some((old, meta, _)) => {
                let (had, wants) = ((meta.uid(), meta.gid()), (0, 0));
                let right = (!options.owner || had == wants)
                    && (!options.mode || meta.mode() & 0o7777 == MODE);
                if *old == text && right {
                    say(&[self.name.as_os_str().as_bytes(), b" unchanged"]);
                    return Ok(());
                }
                (uid, gid) = (Some(had.0), Some(had.1));
                if !options.mode {
                    mode = meta.mode() & 0o7777;
                }
            }
            // An empty copy makes no new file.
            None if text.is_empty() => return Ok(()),
            None => {}
        }
        if options.owner {
            (uid, gid) = (Some(0), Some(0));
        }
        fchown(&self.file, uid, gid)
            .and_then(|()| self.file.set_permissions(Permissions::from_mode(mode)))
            .and_then(|()| self.file.sync_all())
            .map_err(&error)?;
        if let Some((.., original)) = &self.old {
            // Keep the original inode until the last include is durable.
            // link refuses an existing backup without changing it.
            let backup = self.temp.with_extension("tmp.orig");
            fs::hard_link(&self.path, &backup).map_err(failed(&backup))?;
            self.backup = Some(backup.clone());
            if !still_here(&backup, original) || !still_here(&self.path, original) {
                return Err(fail(&[self.name.as_os_str().as_bytes(), b": file changed"]));
            }
            fs::rename(&self.temp, &self.path).map_err(&error)?;
        } else {
            // A new policy must not replace a file created during the edit.
            fs::hard_link(&self.temp, &self.path).map_err(&error)?;
        }
        self.installed = true;
        self.sync_directory().map_err(&error)
    }

    fn sync_directory(&self) -> io::Result<()> {
        let dir = self.path.parent().unwrap_or(Path::new("/"));
        File::open(dir)?.sync_all()
    }

    fn restore(&mut self) {
        if !self.installed {
            return;
        }
        // Leave the backup for recovery if restoration itself fails.
        let backup = self.backup.take();
        let result = if !still_here(&self.path, &self.file) {
            Err(io::Error::other("installed file changed"))
        } else if let (Some(path), Some((.., original))) = (&backup, &self.old) {
            if still_here(path, original) {
                fs::rename(path, &self.path)
            } else {
                Err(io::Error::other("backup changed"))
            }
        } else {
            fs::remove_file(&self.path)
        };
        if let Err(e) = result.and_then(|()| self.sync_directory()) {
            say(&[
                b"unable to restore ",
                self.name.as_os_str().as_bytes(),
                b": ",
                bu_diag::file_error(&e).as_bytes(),
            ]);
        }
    }
}
/// visudo removes only the names it made in this run, and only while they
/// still lead to its own files: the draft that it created or took over from
/// the editor, and the backup link.
impl Drop for Draft {
    fn drop(&mut self) {
        if still_here(&self.temp, &self.file) {
            let _ = fs::remove_file(&self.temp);
        }
        if let (Some(path), Some((.., original))) = (&self.backup, &self.old) {
            if still_here(path, original) {
                let _ = fs::remove_file(path);
            }
        }
    }
}
