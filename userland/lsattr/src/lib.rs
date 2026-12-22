//! lsattr(1): list inode flags (FS_IOC_GETFLAGS, Breenix need K35).
//!
//! The 22 flag columns, their letters, and their long names were observed
//! from e2fsprogs 1.47.2's lsattr in the pinned capture image: each bit was
//! set on its own with debugfs on a loop-mounted ext4 image (btrfs for `C`),
//! and lsattr and lsattr -l were read back. `F`'s column is the one left
//! over; its long name could not be observed (the image's kernel has no
//! casefolding) and is taken from chattr(1)'s description.
//! The project (-p) and version (-v) columns use FS_IOC_FSGETXATTR and
//! FS_IOC_GETVERSION, which Breenix does not provide yet; there the kernel's
//! refusal is reported as for any file whose filesystem lacks them.
#![forbid(unsafe_code)]
use bu_opt::{Arg, Spec};
use bu_sys::storage::flag;
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{FileTypeExt, OpenOptionsExt},
    },
    path::Path,
    process::ExitCode,
};

/// Column order, letter, flag, and long name.
pub const FLAGS: [(char, u32, &str); 22] = [
    ('s', flag::SECRM, "Secure_Deletion"),
    ('u', flag::UNRM, "Undelete"),
    ('S', flag::SYNC, "Synchronous_Updates"),
    ('D', flag::DIRSYNC, "Synchronous_Directory_Updates"),
    ('i', flag::IMMUTABLE, "Immutable"),
    ('a', flag::APPEND, "Append_Only"),
    ('d', flag::NODUMP, "No_Dump"),
    ('A', flag::NOATIME, "No_Atime"),
    ('c', flag::COMPR, "Compression_Requested"),
    ('E', flag::ENCRYPT, "Encrypted"),
    ('j', flag::JOURNAL_DATA, "Journaled_Data"),
    ('I', flag::INDEX, "Indexed_directory"),
    ('t', flag::NOTAIL, "No_Tailmerging"),
    ('T', flag::TOPDIR, "Top_of_Directory_Hierarchies"),
    ('e', flag::EXTENTS, "Extents"),
    ('C', flag::NOCOW, "No_COW"),
    ('x', flag::DAX, "DAX"),
    ('F', flag::CASEFOLD, "Casefold"),
    ('N', flag::INLINE_DATA, "Inline_Data"),
    ('P', flag::PROJINHERIT, "Project_Hierarchy"),
    ('V', flag::VERITY, "Verity"),
    ('m', flag::NOCOMP, "Dont_Compress"),
];

/// The short form: one column per flag, `-` where it is clear.
pub fn short(flags: u32) -> String {
    FLAGS
        .iter()
        .map(|&(c, bit, _)| if flags & bit != 0 { c } else { '-' })
        .collect()
}

/// The long form: the set flags' names, or `---` for none.
pub fn long(flags: u32) -> String {
    let names: Vec<_> = FLAGS
        .iter()
        .filter(|&&(_, bit, _)| flags & bit != 0)
        .map(|&(_, _, name)| name)
        .collect();
    if names.is_empty() {
        "---".into()
    } else {
        names.join(", ")
    }
}

/// Open a file only to query or change it: never block on a FIFO or device
/// and never write, as the flag requests need no access mode beyond reading.
pub fn open_for_flags(path: &Path) -> io::Result<File> {
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(bu_sys::OpenFlags::NONBLOCK as i32)
        .open(path)
}

/// The e2fsprogs diagnostic layout: `NAME: REASON while DOING NAME`.
pub fn report(program: &str, error: &io::Error, doing: &str, path: &OsStr) {
    let mut err = io::stderr().lock();
    let _ = write!(err, "{program}: {} {doing} ", bu_diag::file_error(error))
        .and_then(|_| err.write_all(path.as_bytes()))
        .and_then(|_| err.write_all(b"\n"));
}

const OPTIONS: &[Spec] = &[
    Spec::short_only("recursive", 'R'),
    Spec::short_only("verbose", 'V'),
    Spec::short_only("all", 'a'),
    Spec::short_only("directory", 'd'),
    Spec::short_only("long", 'l'),
    Spec::short_only("project", 'p'),
    Spec::short_only("generation", 'v'),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

const HELP: &str = "Usage: lsattr [-RVadlpv] [FILE]...
List the inode flags of each FILE, or of the files in each directory.
  -R  list directories' contents recursively
  -V  print the program version on standard error first
  -a  list entries whose names start with '.', including . and ..
  -d  list directories like other files
  -l  print long flag names
  -p  print each file's project number
  -v  print each file's version (generation) number
      --help     display this help
      --version  display the version
";

#[derive(Default)]
struct Settings {
    recursive: bool,
    all: bool,
    directories: bool,
    long: bool,
    project: bool,
    generation: bool,
}

struct Lister<W> {
    out: W,
    settings: Settings,
    failed: bool,
}

impl<W: Write> Lister<W> {
    fn fail(&mut self, error: &io::Error, doing: &str, path: &OsStr) -> io::Result<()> {
        self.out.flush()?;
        report("lsattr", error, doing, path);
        self.failed = true;
        Ok(())
    }

    /// One line for one file, or an error.
    fn line(&mut self, path: &OsStr) -> io::Result<()> {
        let file = match open_for_flags(Path::new(path)) {
            Ok(f) => f,
            Err(e) => return self.fail(&e, "While reading flags on", path),
        };
        let flags = match bu_sys::storage::flags(&file) {
            Ok(f) => f,
            Err(e) => return self.fail(&e, "While reading flags on", path),
        };
        let mut prefix = String::new();
        if self.settings.project {
            match bu_sys::storage::project(&file) {
                Ok(p) => prefix.push_str(&format!("{p:5} ")),
                Err(e) => return self.fail(&e, "While reading project on", path),
            }
        }
        if self.settings.generation {
            match bu_sys::storage::version(&file) {
                Ok(v) => prefix.push_str(&format!("{v:<10} ")),
                Err(e) => return self.fail(&e, "While reading version on", path),
            }
        }
        if self.settings.long {
            let mut name = path.as_bytes().to_vec();
            while name.len() < 28 {
                name.push(b' ');
            }
            self.out.write_all(prefix.as_bytes())?;
            self.out.write_all(&name)?;
            writeln!(self.out, " {}", long(flags))
        } else {
            write!(self.out, "{prefix}{} ", short(flags))?;
            self.out.write_all(path.as_bytes())?;
            self.out.write_all(b"\n")
        }
    }

    /// List one operand: a file's own line, or a directory's entries.
    fn operand(&mut self, path: &OsStr) -> io::Result<()> {
        let meta = match std::fs::metadata(path) {
            Ok(m) => m,
            Err(e) => return self.fail(&e, "while trying to stat", path),
        };
        if meta.is_dir() && !self.settings.directories {
            self.directory(path)
        } else {
            self.line(path)
        }
    }

    fn directory(&mut self, dir: &OsStr) -> io::Result<()> {
        let handle = match File::open(dir) {
            Ok(f) => f,
            Err(e) => return self.fail(&e, "while opening directory", dir),
        };
        let mut names = match bu_sys::directory_names(&handle) {
            Ok(n) => n,
            Err(e) => return self.fail(&e, "while reading directory", dir),
        };
        if self.settings.all {
            names.splice(0..0, [OsString::from("."), OsString::from("..")]);
        }
        for name in names {
            if name.as_bytes().first() == Some(&b'.') && !self.settings.all {
                continue;
            }
            let mut path = dir.as_bytes().to_vec();
            path.push(b'/');
            path.extend_from_slice(name.as_bytes());
            let path = OsString::from_vec(path);
            let meta = match std::fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(e) => {
                    self.fail(&e, "while trying to stat", &path)?;
                    continue;
                }
            };
            let kind = meta.file_type();
            // Links, devices, FIFOs, and sockets have no flags of their own
            // to show; only regular files and directories are listed.
            if !(kind.is_file() || kind.is_dir()) || kind.is_symlink() || kind.is_fifo() {
                continue;
            }
            self.line(&path)?;
            if self.settings.recursive && kind.is_dir() && name != "." && name != ".." {
                self.out.write_all(b"\n")?;
                self.out.write_all(path.as_bytes())?;
                self.out.write_all(b":\n")?;
                self.directory(&path)?;
                self.out.write_all(b"\n")?;
            }
        }
        Ok(())
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics("lsattr");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => {
            let _ = writeln!(
                io::stderr(),
                "lsattr: {}\nUsage: lsattr [-RVadlpv] [FILE]...",
                e.to_string_lossy()
            );
            return ExitCode::FAILURE;
        }
    };
    let mut settings = Settings::default();
    for o in &parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            "recursive" => settings.recursive = true,
            "all" => settings.all = true,
            "directory" => settings.directories = true,
            "long" => settings.long = true,
            "project" => settings.project = true,
            "generation" => settings.generation = true,
            // -V names the program and goes on, as the reference does.
            _ => {
                let _ = writeln!(
                    io::stderr(),
                    "{}",
                    bu_diag::version_line("lsattr", env!("CARGO_PKG_VERSION"))
                );
            }
        }
    }
    let mut lister = Lister {
        out: io::BufWriter::new(bu_sys::Stdout),
        settings,
        failed: false,
    };
    let operands: Vec<&OsStr> = if parsed.operands.is_empty() {
        vec![OsStr::new(".")]
    } else {
        parsed.operands.clone()
    };
    let result = operands
        .iter()
        .try_for_each(|path| lister.operand(path))
        .and_then(|()| lister.out.flush());
    match result {
        Ok(()) => ExitCode::from(u8::from(lister.failed)),
        Err(e) => diag.finish(Err(e), 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Lines the reference printed for these flags in the capture image.
    #[test]
    fn columns_match_the_reference() {
        assert_eq!(short(0), "----------------------");
        assert_eq!(short(flag::NODUMP | flag::NOATIME), "------dA--------------");
        assert_eq!(
            short(flag::DIRSYNC | flag::TOPDIR | flag::INLINE_DATA | flag::PROJINHERIT),
            "---D---------T----NP--"
        );
        assert_eq!(short(flag::INDEX | flag::EXTENTS), "-----------I--e-------");
        assert_eq!(short(flag::EXTENTS | flag::DAX), "--------------e-x-----");
        assert_eq!(short(flag::NOCOW), "---------------C------");
        assert_eq!(short(flag::ENCRYPT | flag::EXTENTS), "---------E----e-------");
        assert_eq!(short(flag::VERITY | flag::EXTENTS), "--------------e-----V-");
        assert_eq!(short(flag::NOCOMP | flag::EXTENTS), "--------------e------m");
        assert_eq!(
            long(flag::DIRSYNC | flag::TOPDIR | flag::INLINE_DATA | flag::PROJINHERIT),
            "Synchronous_Directory_Updates, Top_of_Directory_Hierarchies, Inline_Data, Project_Hierarchy"
        );
        assert_eq!(long(flag::SECRM | flag::INLINE_DATA), "Secure_Deletion, Inline_Data");
        assert_eq!(long(0), "---");
    }

    #[test]
    fn every_column_has_its_own_bit() {
        let all = FLAGS.iter().fold(0, |acc, &(_, bit, _)| {
            assert_eq!(acc & bit, 0);
            acc | bit
        });
        assert_eq!(short(all).chars().filter(|&c| c == '-').count(), 0);
    }
}
