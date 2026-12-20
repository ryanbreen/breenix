//! Reading the policy files: whom they may belong to, and includes.
use super::{parse::parse, rules::Spec, Defaults, Error, Policy};
use libbreenix::accounts::policy;
use std::{
    ffi::OsString,
    fs, io,
    io::Read,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::{Path, PathBuf},
};

pub const POLICY: &str = "/etc/sudoers";
const LIMIT: u64 = 1024 * 1024;
/// sudoers(5): the depth that ends an include loop.
const DEPTH: usize = 128;

/// One file of a policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    pub path: PathBuf,
    /// Found through an `@includedir`.
    pub directory: bool,
}

/// `@include PATH` or `@includedir PATH`.
pub struct Directive {
    pub path: Vec<u8>,
    pub directory: bool,
}

/// Gives a file's bytes, or what is wrong with it. For an include directory,
/// which the second argument tells, it only says whether the directory will do.
pub type Reader<'a> = &'a mut dyn FnMut(&Path, bool) -> Result<Vec<u8>, String>;

struct Loader<'a> {
    host: &'a [u8],
    read: Reader<'a>,
    files: Vec<File>,
}

/// The policy in `path` and its includes. Without a policy, the result
/// still has the files that were read, for a program that repairs them.
pub fn load(path: &Path, host: &[u8], read: Reader<'_>) -> Result<Policy, (Vec<File>, Vec<Error>)> {
    let mut loader = Loader {
        host,
        read,
        files: Vec::new(),
    };
    let mut policy = Policy::default();
    let mut errors = Vec::new();
    loader.file(
        path,
        (0, false),
        &mut policy.defaults,
        &mut policy.specs,
        &mut errors,
    );
    if !errors.is_empty() {
        return Err((loader.files, errors));
    }
    policy.files = loader.files;
    Ok(policy)
}

impl Loader<'_> {
    fn file(
        &mut self,
        path: &Path,
        (depth, directory): (usize, bool),
        defaults: &mut Defaults,
        specs: &mut Vec<Spec>,
        errors: &mut Vec<Error>,
    ) {
        let bytes = match (self.read)(path, false) {
            Ok(bytes) => bytes,
            Err(why) => {
                errors.push(Error {
                    file: path.to_owned(),
                    at: None,
                    why,
                });
                return;
            }
        };
        self.files.push(File {
            path: path.to_owned(),
            directory,
        });
        let mut include = |directive: Directive,
                           defaults: &mut Defaults,
                           specs: &mut Vec<Spec>,
                           errors: &mut Vec<Error>| {
            if depth == DEPTH {
                return Err("too many levels of includes".into());
            }
            let target = self.target(path, &directive.path);
            if !directive.directory {
                self.file(&target, (depth + 1, directory), defaults, specs, errors);
                return Ok(());
            }
            // No directory means no files.
            if fs::metadata(&target).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
                return Ok(());
            }
            let found = (self.read)(&target, true)
                .and_then(|_| directory_files(&target).map_err(|e| format!(": {e}")));
            let files = match found {
                Ok(files) => files,
                Err(why) => {
                    errors.push(Error {
                        file: target,
                        at: None,
                        why,
                    });
                    return Ok(());
                }
            };
            for file in files {
                self.file(&file, (depth + 1, true), defaults, specs, errors);
            }
            Ok(())
        };
        parse(path, &bytes, defaults, specs, errors, &mut include);
    }

    /// `%h` is the short host name. A relative path starts at the directory
    /// of the file that includes it.
    fn target(&self, from: &Path, path: &[u8]) -> PathBuf {
        let mut text = Vec::new();
        let mut rest = path;
        while let Some((&byte, tail)) = rest.split_first() {
            if let Some(tail) = rest.strip_prefix(b"%h") {
                let short = self.host.split(|&b| b == b'.').next().unwrap_or_default();
                text.extend(short.iter().map(|&b| if b == b'/' { b'_' } else { b }));
                rest = tail;
            } else {
                text.push(byte);
                rest = tail;
            }
        }
        let parent = from.parent().unwrap_or(Path::new("/"));
        parent.join(OsString::from_vec(text))
    }
}

/// The files of an include directory in byte order, without the names that
/// package managers and editors leave behind.
fn directory_files(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let name = path.file_name().unwrap_or_default().as_bytes();
        let skipped = name.ends_with(b"~") || name.contains(&b'.');
        if !skipped && !fs::metadata(&path).is_ok_and(|meta| meta.is_dir()) {
            files.push(path);
        }
    }
    files.sort_unstable();
    Ok(files)
}

/// Read a file, or check a directory, that only root can have written.
pub fn trusted(path: &Path, directory: bool) -> Result<Vec<u8>, String> {
    let failed = |e: io::Error| format!(": {e}");
    let check = |meta: &fs::Metadata| {
        let (uid, gid, mode) = (meta.uid(), meta.gid(), meta.mode());
        if directory && !meta.is_dir() {
            Err(" is not a directory".into())
        } else if !directory && !meta.is_file() {
            Err(" is not a regular file".into())
        } else if uid != 0 {
            Err(format!(" is owned by uid {uid}, should be 0"))
        } else if mode & 0o002 != 0 {
            Err(" is world writable".into())
        } else if gid != 0 {
            Err(format!(" is owned by gid {gid}, should be 0"))
        } else if mode & 0o020 != 0 {
            Err(" is group writable".to_string())
        } else {
            Ok(())
        }
    };
    // Before the open, so that a FIFO cannot hold it up.
    check(&fs::metadata(path).map_err(failed)?)?;
    if directory {
        return Ok(Vec::new());
    }
    let file = fs::File::open(path).map_err(failed)?;
    check(&file.metadata().map_err(failed)?)?;
    bounded(file)
}

/// The bytes of an open file, unless it is too large for a policy.
pub fn bounded(file: fs::File) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!(": {e}"))?;
    if bytes.len() as u64 > LIMIT {
        return Err(" is larger than 1 MiB".into());
    }
    Ok(bytes)
}

/// The policy sudo acts on. A system whose `/etc/sudo.policy` has not been
/// migrated yet is governed by the sudoers text that the migration will write,
/// so a new sudo on an old `/etc` locks nobody out.
pub fn installed(root: &Path, host: &[u8]) -> Result<Policy, (Vec<File>, Vec<Error>)> {
    let main = root.join(POLICY.trim_start_matches('/'));
    load(&main, host, &mut |path, directory| {
        if path == main {
            if let Some(text) = policy::unmigrated(root) {
                return Ok(text.into_bytes());
            }
        }
        trusted(path, directory)
    })
}
