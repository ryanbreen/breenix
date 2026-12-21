//! hardlink(1).
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use bu_regex::Regex;
use std::{
    cmp::Ordering,
    collections::{BTreeMap, HashSet},
    ffi::OsStr,
    fs::{self, File, Metadata},
    io::{self, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};
use std::{ffi::OsString, process::ExitCode};
const NAME: &str = "hardlink";
fn fail(msg: impl AsRef<std::ffi::OsStr>) -> ! {
    bu_run::fail(NAME, msg, 1)
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let p = bu_opt::parse_native(
        &[
            Spec::new("content", Some('c'), Flag),
            Spec::new("io-size", Some('b'), Required),
            Spec::new("respect-dir", Some('d'), Flag),
            Spec::new("respect-name", Some('f'), Flag),
            Spec::new("prioritize-trees", Some('F'), Flag),
            Spec::new("include", Some('i'), Required),
            Spec::new("list-duplicates", Some('l'), Flag),
            Spec::new("maximize", Some('m'), Flag),
            Spec::new("minimize", Some('M'), Flag),
            Spec::new("mount", None, Flag),
            Spec::new("dry-run", Some('n'), Flag),
            Spec::new("ignore-owner", Some('o'), Flag),
            Spec::new("keep-oldest", Some('O'), Flag),
            Spec::new("ignore-mode", Some('p'), Flag),
            Spec::new("quiet", Some('q'), Flag),
            Spec::new("cache-size", Some('r'), Required),
            Spec::new("reflink", None, Optional),
            Spec::new("skip-reflinks", None, Flag),
            Spec::new("real-size", None, Flag),
            Spec::new("minimum-size", Some('s'), Required),
            Spec::new("maximum-size", Some('S'), Required),
            Spec::new("ignore-time", Some('t'), Flag),
            Spec::new("verbose", Some('v'), Flag),
            Spec::new("exclude", Some('x'), Required),
            Spec::new("exclude-subtree", None, Required),
            Spec::new("respect-xattrs", Some('X'), Flag),
            Spec::new("method", Some('y'), Required),
            Spec::new("zero", Some('z'), Flag),
            Spec::new("help", Some('h'), Flag),
            Spec::new("version", Some('V'), Flag),
        ],
        &args,
        false,
        |_| false,
    )
    .unwrap_or_else(|mut e| {
        e.push(format!("\nTry '{NAME} --help' for more information."));
        fail(e)
    });
    for o in &p.options {
        match o.name {
            "help" => {
                println!("Usage: hardlink [OPTIONS] FILE|DIRECTORY...\nWork on idle trees.\nCompare bytes before replacing a duplicate by a hard link.\nBy default mode, owner, group, and modification time must match.\nUse -c for content alone or -t to ignore timestamps.\nInspect first with -n.\nUse -q for silence, -v for detail, and -l to list groups.\nLinked names share later writes.\n-c,--content\n-b ARG,--io-size ARG\n-d,--respect-dir\n-f,--respect-name\n-F,--prioritize-trees\n-i ARG,--include ARG\n-l,--list-duplicates\n-m,--maximize\n-M,--minimize\n--mount\n-n,--dry-run\n-o,--ignore-owner\n-O,--keep-oldest\n-p,--ignore-mode\n-q,--quiet\n-r ARG,--cache-size ARG\n--reflink[=VALUE]\n--skip-reflinks\n--real-size\n-s ARG,--minimum-size ARG\n-S ARG,--maximum-size ARG\n-t,--ignore-time\n-v,--verbose\n-x ARG,--exclude ARG\n--exclude-subtree ARG\n-X,--respect-xattrs\n-y ARG,--method ARG\n-z,--zero\n-h,--help\n-V,--version");
                return ExitCode::SUCCESS;
            }
            "version" => {
                println!("{NAME} {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            _ => (),
        }
    }

    let has = |name| p.options.iter().any(|o| o.name == name);
    let arg = |name| {
        p.options
            .iter()
            .rev()
            .find(|o| o.name == name)
            .and_then(|o| o.value)
    };
    let size = |name, default| match arg(name) {
        None => default,
        Some(v) if v == "0" => 0,
        Some(v) => match v.to_str().and_then(bu_human::parse) {
            Some(bu_human::BlockSize::Fixed(n, _)) => {
                u64::try_from(n.get()).unwrap_or_else(|_| fail("size overflow"))
            }
            _ => fail(format!("invalid {name}")),
        },
    };
    if p.operands.is_empty() {
        fail("no directory or file specified")
    }
    if has("maximize") && has("minimize") {
        fail("conflicting link count preferences")
    }
    if has("skip-reflinks") || arg("reflink").is_some_and(|v| v != "never" && v != "auto") {
        fail("reflinks are not supported")
    }
    let method = arg("method")
        .unwrap_or(OsStr::new("memcmp"))
        .to_str()
        .unwrap_or("");
    if !matches!(method, "sha1" | "sha256" | "memcmp" | "crc32c") {
        fail("unknown comparison method")
    }
    let block = size("io-size", 8192).min(8 << 20) as usize;
    if block == 0 {
        fail("invalid I/O size")
    }
    let budget = size("cache-size", 10 << 20);
    let min = size("minimum-size", 1);
    let max = size("maximum-size", 0);
    let verbose = p.options.iter().filter(|o| o.name == "verbose").count();
    let list = has("list-duplicates");
    let dry = has("dry-run") || list;
    let quiet = has("quiet");
    if quiet && verbose != 0 {
        fail("mutually exclusive arguments: --quiet --verbose")
    }
    let regex = |key| {
        p.options
            .iter()
            .filter(|o| o.name == key)
            .map(|o| {
                Regex::new_bytes(
                    o.value.unwrap().as_bytes(),
                    bu_regex::Options {
                        extended: true,
                        ..Default::default()
                    },
                )
                .unwrap_or_else(|_| fail("invalid regular expression"))
            })
            .collect::<Vec<_>>()
    };
    let include = regex("include");
    let exclude = regex("exclude");
    let subtree = regex("exclude-subtree");
    let mut by_size = BTreeMap::new();
    let mut paths = HashSet::new();
    let mut total = 0;
    let start = std::time::Instant::now();
    for (tree, operand) in p.operands.iter().enumerate() {
        let root = Path::new(operand);
        bu_walk::walk(
            &bu_walk::Disk,
            root,
            bu_walk::Options {
                one_file_system: has("mount"),
                ..Default::default()
            },
            |path, event| {
                let result = (|| -> io::Result<()> {
                    if !matches!(event?,bu_walk::Event::Leaf(n) if !n.symlink) {
                        return Ok(());
                    }
                    let m = fs::symlink_metadata(path)?;
                    if !m.is_file() {
                        return Ok(());
                    }
                    total += 1;
                    let n = if has("real-size") {
                        m.blocks().saturating_mul(512)
                    } else {
                        m.len()
                    };
                    if n < min || (max != 0 && n > max) {
                        return Ok(());
                    }
                    let relative = path.strip_prefix(root).unwrap_or(path);
                    if relative
                        .ancestors()
                        .skip(1)
                        .any(|d| matches_any(&subtree, d))
                    {
                        return Ok(());
                    }
                    if !matches_any(&include, path)
                        && ((!include.is_empty() && exclude.is_empty())
                            || matches_any(&exclude, path))
                    {
                        return Ok(());
                    }
                    let full = path.canonicalize()?;
                    if !paths.insert(full.clone()) {
                        return Ok(());
                    }
                    let dir = relative.parent().unwrap_or(Path::new("")).to_owned();
                    let entry = Entry {
                        path: full,
                        tree,
                        dir,
                        m,
                    };
                    by_size
                        .entry((entry.m.dev(), entry.m.len()))
                        .or_insert_with(Vec::new)
                        .push(entry);
                    Ok(())
                })();
                if let Err(e) = result {
                    warn("read", path, &e);
                }
            },
        );
    }
    let mut linked = 0;
    let mut saved = 0u64;
    let mut compared = 0u64;
    let mut xattrs = 0u64;
    let mut groups = 0u64;
    let mut out = io::BufWriter::new(io::stdout().lock());
    let mut run = || -> io::Result<()> {
        for entries in by_size.values_mut().filter(|v| v.len() > 1) {
            entries.sort_by(|a, b| {
                let tree = if has("prioritize-trees") {
                    a.tree.cmp(&b.tree)
                } else {
                    Ordering::Equal
                };
                let links = if has("maximize") {
                    b.m.nlink().cmp(&a.m.nlink())
                } else if has("minimize") {
                    a.m.nlink().cmp(&b.m.nlink())
                } else {
                    Ordering::Equal
                };
                let time = modified(&a.m).cmp(&modified(&b.m));
                tree.then(links)
                    .then(if has("keep-oldest") {
                        time
                    } else {
                        time.reverse()
                    })
                    .then(a.path.cmp(&b.path))
            });
            let mut buckets: BTreeMap<Vec<u8>, Vec<(&Entry, Option<u64>)>> = BTreeMap::new();
            let hash = method != "memcmp" && entries.len() as u64 <= budget / 32;
            'items: for item in entries.iter() {
                let digest = if hash {
                    match fingerprint(item, method, block) {
                        Ok(bytes) => bytes,
                        Err(e) => {
                            warn("read", &item.path, &e);
                            continue;
                        }
                    }
                } else {
                    Vec::new()
                };
                let candidates = buckets.entry(digest).or_default();
                let mut found = false;
                for (keep, group) in candidates.iter_mut() {
                    if keep.m.ino() == item.m.ino() {
                        found = true;
                        break;
                    }
                    if (has("respect-dir") && keep.dir != item.dir)
                        || (has("respect-name") && keep.path.file_name() != item.path.file_name())
                    {
                        continue;
                    }
                    if !has("content")
                        && ((!has("ignore-mode") && keep.m.mode() != item.m.mode())
                            || (!has("ignore-owner")
                                && (keep.m.uid(), keep.m.gid()) != (item.m.uid(), item.m.gid()))
                            || (!has("ignore-time") && modified(&keep.m) != modified(&item.m)))
                    {
                        continue;
                    }
                    compared += 1;
                    if !quiet && verbose > 1 && !list {
                        out.write_all(
                            &[
                                b"Comparing " as &[u8],
                                keep.bytes(),
                                b" and ",
                                item.bytes(),
                                b"\n",
                            ]
                            .concat(),
                        )?
                    }
                    let check_attrs = has("respect-xattrs");
                    if check_attrs {
                        xattrs += 1;
                    }
                    match equal(keep, item, block, check_attrs) {
                        Ok(true) => (),
                        Ok(false) => continue,
                        Err(e) => {
                            warn("compare", &item.path, &e);
                            continue 'items;
                        }
                    }
                    if list {
                        let mut print = |id: u64, path: &Entry| -> io::Result<()> {
                            write!(out, "{id:016x}\t")?;
                            out.write_all(path.bytes())?;
                            out.write_all(if has("zero") { b"\0" } else { b"\n" })
                        };
                        if group.is_none() {
                            groups += 1;
                            *group = Some(groups);
                            print(groups, keep)?
                        }
                        print(group.unwrap(), item)?;
                    } else {
                        if !dry {
                            if let Err(e) = replace(keep, item) {
                                warn("link", &item.path, &e);
                                continue 'items;
                            }
                        }
                        if !quiet && verbose != 0 {
                            if dry {
                                write!(out, "[DryRun] ")?
                            }
                            out.write_all(
                                &[b"Linking " as &[u8], keep.bytes(), b" to ", item.bytes()]
                                    .concat(),
                            )?;
                            writeln!(out, " (-{} B)", item.m.len())?
                        }
                    }
                    linked += 1;
                    if item.m.nlink() == 1 {
                        saved = saved.saturating_add(item.m.len())
                    }
                    found = true;
                    break;
                }
                if !found {
                    candidates.push((item, None))
                }
            }
        }
        if !quiet && !list {
            writeln!(out,"Mode:                     {}\nMethod:                   {method}\nFiles:                    {total}\nLinked:                   {linked} files\nCompared:                 {xattrs} xattrs\nCompared:                 {compared} files\nSaved:                    {saved} B\nDuration:                 {:.6} seconds",if dry{"dry-run"}else{"real"},start.elapsed().as_secs_f64())?
        }
        out.flush()
    };
    run().unwrap_or_else(|e| fail(bu_run::file_error(&e)));
    ExitCode::SUCCESS
}
fn warn(action: &str, path: &Path, error: &io::Error) {
    let mut message = OsString::from(format!("{NAME}: cannot {action} "));
    message.push(path);
    message.push(format!(": {}\n", bu_run::file_error(error)));
    let _ = io::stderr().write_all(message.as_bytes());
}

struct Entry {
    path: PathBuf,
    tree: usize,
    dir: PathBuf,
    m: Metadata,
}
fn modified(m: &Metadata) -> (i64, i64) {
    (m.mtime(), m.mtime_nsec())
}
fn matches_any(patterns: &[Regex], path: &Path) -> bool {
    patterns.iter().any(|r| {
        r.is_match_bytes(path.as_os_str().as_bytes())
            .unwrap_or_else(|_| fail("regular expression match failed"))
    })
}
impl Entry {
    fn bytes(&self) -> &[u8] {
        self.path.as_os_str().as_bytes()
    }
    fn check(&self, m: &Metadata) -> io::Result<()> {
        let key = |v: &Metadata| {
            (
                v.dev(),
                v.ino(),
                v.len(),
                modified(v),
                v.mode(),
                v.uid(),
                v.gid(),
            )
        };
        if key(m) != key(&self.m) {
            return Err(io::Error::other("file changed during comparison"));
        }
        Ok(())
    }
    fn open(&self) -> io::Result<File> {
        use bu_sys::OpenFlags;
        let f = File::options()
            .read(true)
            .custom_flags((OpenFlags::NOFOLLOW | OpenFlags::NONBLOCK) as i32)
            .open(&self.path)?;
        self.check(&f.metadata()?)?;
        Ok(f)
    }
}
fn fingerprint(entry: &Entry, method: &str, block: usize) -> io::Result<Vec<u8>> {
    let mut file = entry.open()?;
    let mut buf = vec![0; block];
    let mut digest = bu_hash::new(method, None);
    let mut crc = !0u32;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if let Some(h) = digest.as_mut() {
            h.update(&buf[..n])
        } else {
            for &byte in &buf[..n] {
                crc ^= u32::from(byte);
                for _ in 0..8 {
                    crc = (crc >> 1) ^ if crc & 1 != 0 { 0x82f63b78 } else { 0 }
                }
            }
        }
    }
    Ok(digest.map_or_else(|| (!crc).to_be_bytes().to_vec(), |h| h.finish()))
}
// A fingerprint only narrows the search. Even a collision must pass
// a complete comparison through two verified regular file descriptors.
fn equal(a: &Entry, b: &Entry, block: usize, xattrs: bool) -> io::Result<bool> {
    let (mut f, mut g) = (a.open()?, b.open()?);
    if xattrs && attributes(&f)? != attributes(&g)? {
        return Ok(false);
    }
    let (mut x, mut y) = (vec![0; block], vec![0; block]);
    let mut left = a.m.len();
    while left > 0 {
        let n = left.min(block as u64) as usize;
        f.read_exact(&mut x[..n])?;
        g.read_exact(&mut y[..n])?;
        if x[..n] != y[..n] {
            return Ok(false);
        }
        left -= n as u64;
    }
    a.check(&f.metadata()?)?;
    b.check(&g.metadata()?)?;
    Ok(true)
}
fn replace(a: &Entry, b: &Entry) -> io::Result<()> {
    let tmp = b
        .path
        .with_file_name(format!(".hardlink-{}-{}", std::process::id(), b.m.ino()));
    fs::hard_link(&a.path, &tmp)?;
    let result = (|| {
        a.check(&fs::symlink_metadata(&tmp)?)?;
        b.check(&fs::symlink_metadata(&b.path)?)?;
        fs::rename(&tmp, &b.path)
    })();
    if result.is_err() {
        fs::remove_file(&tmp)?
    }
    result
}
fn attributes(f: &File) -> io::Result<BTreeMap<Vec<u8>, Vec<u8>>> {
    let mut names = vec![0; 65536];
    #[cfg(not(target_os = "breenix"))]
    let n = bu_sys::xattr::list(f, &mut names)?;
    #[cfg(target_os = "breenix")]
    let fd = {
        use std::os::fd::AsRawFd;
        libbreenix::Fd::from_raw(f.as_raw_fd() as u64)
    };
    #[cfg(target_os = "breenix")]
    let n =
        libbreenix::fs::flistxattr(fd, &mut names).map_err(|e| io::Error::other(e.to_string()))?;
    let mut out = BTreeMap::new();
    for name in names[..n].split(|&b| b == 0).filter(|s| !s.is_empty()) {
        let mut value = vec![0; 65536];
        #[cfg(not(target_os = "breenix"))]
        let len = bu_sys::xattr::get(f, name, &mut value)?;
        #[cfg(target_os = "breenix")]
        let len = libbreenix::fs::fgetxattr(fd, name, &mut value)
            .map_err(|e| io::Error::other(e.to_string()))?;
        value.truncate(len);
        out.insert(name.to_vec(), value);
    }
    Ok(out)
}
