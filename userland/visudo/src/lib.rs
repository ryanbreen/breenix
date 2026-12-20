//! visudo(8): edit the sudoers file under a lock, and install it only when it
//! parses. Written from the manual. The policy is judged as a whole, with the
//! edited copies in the place of the files they will replace.
#![forbid(unsafe_code)]
use bu_login::input::Held;
use bu_opt::{Arg, Spec};
use bu_sudoers::{Defaults, Error, Policy, POLICY};
use bu_sys::signal::{Sigaction, SIGINT, SIGQUIT};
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
            draft.edit(&editor, broken(&draft.path))?;
        }
        while let Err((_, errors)) = self.load(&drafts, true) {
            self.report(&errors);
            match question() {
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
                drafts[index].edit(&editor, line)?;
            }
        }
        for index in 0..drafts.len() {
            if let Err(status) = drafts[index].install(self) {
                for draft in drafts[..=index].iter_mut().rev() {
                    draft.restore();
                }
                return Err(status);
            }
        }
        // A successful save accepts the editor's output, including a
        // replacement with unchanged bytes or a newly linked policy.
        for draft in &mut drafts {
            draft.cleanup = true;
        }
        Ok(())
    }
}

/// "What now?" The answer is `e`, `x`, or `Q`.
fn question() -> u8 {
    loop {
        let _ = io::stderr().lock().write_all(b"What now? ");
        // Unbuffered, so that what is typed ahead reaches the editor.
        let mut answer = Vec::new();
        while !answer.ends_with(b"\n") && answer.len() < 256 {
            let mut byte = [0];
            match bu_sys::shell::read(0, &mut byte) {
                Ok(1) => answer.push(byte[0]),
                // The end of the input is an x.
                _ => return b'x',
            }
        }
        match answer[..] {
            [answer @ (b'e' | b'x' | b'Q'), b'\n'] => return answer,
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
    file: File,
    cleanup: bool,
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

/// Lock an open file that is still at this path.
fn lock(path: &Path, name: &Path, file: &File) -> Result<(), u8> {
    let busy = || {
        let name = if name == Path::new(POLICY) {
            &b"sudoers file"[..]
        } else {
            name.as_os_str().as_bytes()
        };
        fail(&[name, b" busy, try again later."])
    };
    bu_sys::lock_exclusive(file.as_fd()).map_err(|e| match e.kind() {
        io::ErrorKind::WouldBlock => busy(),
        _ => failed(path)(e),
    })?;
    // Another visudo may have replaced the file between the open and the lock.
    if !still_here(path, file) {
        return Err(busy());
    }
    Ok(())
}

impl Draft {
    fn open(name: &Path) -> Result<Self, u8> {
        // The rename at the end must not replace a link with a file.
        let path = real(name);
        let mut old = None;
        match File::open(&path) {
            Ok(file) => {
                lock(&path, name, &file)?;
                let meta = file.metadata().map_err(failed(name))?;
                let bytes = read(&path)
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
                let cwd = std::env::current_dir().ok();
                let relative = cwd.as_ref().and_then(|dir| temp.strip_prefix(dir).ok());
                failed(relative.unwrap_or(&temp))(e)
            })?;
        let mut draft = Self {
            name: name.to_owned(),
            path,
            temp,
            old,
            file,
            cleanup: true,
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

    fn edit(&mut self, editor: &Editor, line: Option<usize>) -> Result<(), u8> {
        self.check_copy()?;
        let mut command = Command::new(&editor.path);
        command.args(&editor.args);
        if let Some(line) = line {
            command.arg(format!("+{line}"));
        }
        command.arg(&self.temp);
        let status = {
            // A caught signal is back at its default in the editor, which
            // handles the terminal's signals on its own.
            let _held =
                Held::set(&[SIGINT, SIGQUIT], Sigaction::counted()).map_err(failed(&self.name))?;
            command.status().map_err(failed(&editor.path))?
        };
        if !status.success() {
            let name = editor.path.as_os_str().as_bytes();
            return Err(fail(&[
                b"editor (",
                name,
                b") failed, ",
                self.name.as_os_str().as_bytes(),
                b" unchanged",
            ]));
        }
        // Editors such as vi save by rename. Only take the new file after
        // success, while it is a regular file with a single name.
        if !still_here(&self.temp, &self.file) {
            let error = failed(&self.temp);
            let meta = fs::symlink_metadata(&self.temp).map_err(&error)?;
            if !meta.is_file()
                || meta.nlink() != 1
                || meta.uid() != self.file.metadata().map_err(&error)?.uid()
            {
                return Err(fail(&[
                    self.temp.as_os_str().as_bytes(),
                    b": unsafe replacement",
                ]));
            }
            let file = File::options()
                .read(true)
                .write(true)
                .custom_flags(bu_sys::OpenFlags::NOFOLLOW as i32)
                .open(&self.temp)
                .map_err(&error)?;
            lock(&self.temp, &self.temp, &file)?;
            self.file = file;
            self.cleanup = false;
        }
        self.check_copy()?;
        let text = read(&self.temp)
            .map_err(|why| fail(&[self.temp.as_os_str().as_bytes(), why.as_bytes()]))?;
        if text.is_empty() && self.old.as_ref().is_some_and(|(old, ..)| !old.is_empty()) {
            let name = self.name.as_os_str().as_bytes();
            return Err(fail(&[b"the edited copy is empty, ", name, b" unchanged"]));
        }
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
impl Drop for Draft {
    fn drop(&mut self) {
        if self.cleanup && still_here(&self.temp, &self.file) {
            let _ = fs::remove_file(&self.temp);
        }
        if let (Some(path), Some((.., original))) = (&self.backup, &self.old) {
            if still_here(path, original) {
                let _ = fs::remove_file(path);
            }
        }
    }
}
