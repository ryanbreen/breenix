use bu_elf::{cli::*, Elf};
use std::{ffi::OsString, io::Write, process::ExitCode};
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    run(
        "ldd",
        env!("CARGO_PKG_VERSION"),
        argv,
        &[
            Spec::new("verbose", Some('v'), Arg::Flag),
            Spec::new("data-relocs", Some('d'), Arg::Flag),
            Spec::new("function-relocs", Some('r'), Arg::Flag),
            Spec::new("unused", Some('u'), Arg::Flag),
            Spec::new("version", None, Arg::Flag),
            Spec::new("help", None, Arg::Flag),
        ],
        r#"Usage: ldd [OPTIONS] FILE ...
Read the dependency graph without starting a program or its interpreter.
  -v   include library requirements
  -d   check data references
  -r   also check function references
  -u   report unused direct dependencies"#,
        execute,
    )
}

use bu_elf::string;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    ffi::OsStr,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};
fn expand(s: &[u8], origin: &Path, machine: u16) -> PathBuf {
    let mut out = Vec::new();
    let mut rest = s;
    while !rest.is_empty() {
        let mut matched = false;
        for (key, v) in [
            ("ORIGIN", origin.as_os_str().as_bytes()),
            ("LIB", b"lib".as_slice()),
            (
                "PLATFORM",
                if machine == 183 {
                    b"aarch64".as_slice()
                } else {
                    b"x86_64".as_slice()
                },
            ),
        ] {
            for token in [format!("\u{24}{key}"), format!("\u{24}{{{key}}}")] {
                if let Some(next) = rest.strip_prefix(token.as_bytes()) {
                    out.extend_from_slice(v);
                    rest = next;
                    matched = true;
                    break;
                }
            }
            if matched {
                break;
            }
        }
        if !matched {
            out.push(rest[0]);
            rest = &rest[1..]
        }
    }
    PathBuf::from(OsStr::from_bytes(&out))
}
type Search = Vec<PathBuf>;
struct Library {
    needed: Vec<Vec<u8>>,
    paths: Search,
    inherited: Search,
    imports: Vec<Vec<u8>>,
    exports: Vec<Vec<u8>>,
}
fn inspect(e: &Elf, path: &Path, parents: &[PathBuf], a: &Args) -> Result<Library> {
    let entries = e.dynamic().map_err(bad)?;
    let origin = path.parent().unwrap_or(Path::new("."));
    let mut paths = Vec::new();
    let mut needed = vec![];
    let mut run = None;
    let mut rpath = None;
    for &(tag, v) in &entries {
        if matches!(tag, 1 | 15 | 29) {
            let s = string(e.dynstr(&entries).map_err(bad)?, v).map_err(bad)?;
            match tag {
                1 => needed.push(expand(s, origin, e.machine).as_os_str().as_bytes().to_vec()),
                15 => rpath = Some(s),
                _ => run = Some(s),
            }
        }
    }
    let split = |val: &[u8]| {
        val.split(|&b| b == b':' || b == b';')
            .map(|s| expand(s, origin, e.machine))
            .collect::<Vec<_>>()
    };
    if run.is_none() {
        if let Some(s) = rpath {
            paths.extend(split(s))
        }
        paths.extend_from_slice(parents)
    }
    let inherited = paths.clone();
    if let Some(s) = std::env::var_os("LD_LIBRARY_PATH") {
        paths.extend(split(s.as_bytes()))
    }
    if let Some(s) = run {
        paths.extend(split(s))
    }
    let triple = if e.machine == 183 {
        "aarch64-linux-gnu"
    } else {
        "x86_64-linux-gnu"
    };
    for dir in ["/lib", "/usr/lib"] {
        paths.push(Path::new(dir).join(triple));
        paths.push(dir.into())
    }
    let (mut imports, mut exports) = (vec![], vec![]);
    if a.has("unused") || a.has("function-relocs") || a.has("data-relocs") {
        // Undefined calls can have STT_NOTYPE. DT_JMPREL identifies lazy
        // references even when the symbol carries no function type.
        let data_only = !a.has("function-relocs") && !a.has("unused");
        for (index, table) in e.sections.iter().enumerate().filter(|(_, s)| s.kind == 11) {
            let mut lazy = HashSet::new();
            if data_only {
                for rel in e.sections.iter().filter(|s| {
                    matches!(s.kind, 4 | 9)
                        && s.link as usize == index
                        && entries.contains(&(23, s.addr))
                }) {
                    for row in e.relocations(rel).map_err(bad)? {
                        lazy.insert((row.info >> 32) as usize);
                    }
                }
            }
            for (i, s) in e.symbols(table).map_err(bad)?.into_iter().enumerate() {
                if s.bind() == 0 || s.name.is_empty() {
                    continue;
                }
                if s.shndx != 0 {
                    exports.push(s.name.to_vec())
                } else if s.bind() != 2 && (!data_only || (s.kind() != 2 && !lazy.contains(&i))) {
                    imports.push(s.name.to_vec())
                }
            }
        }
    }
    Ok(Library {
        needed,
        paths,
        inherited,
        imports,
        exports,
    })
}
fn execute(a: &Args, w: &mut dyn Write) -> Result {
    if a.0.operands.is_empty() {
        return Err(bad("missing file arguments"));
    }
    each(a, w, |e, file, w| {
        if a.0.operands.len() > 1 {
            w.write_all(file)?;
            writeln!(w, ":")?
        }
        if !e.programs.iter().any(|p| p.kind == 2) {
            eprintln!("\tnot a dynamic executable");
            return Err(bad(""));
        }
        let path = Path::new(OsStr::from_bytes(file)).canonicalize()?;
        let root = inspect(e, &path, &[], a)?;
        let interpreter = e
            .programs
            .iter()
            .find(|p| p.kind == 3)
            .map(|p| string(p.data, 0).map_err(bad))
            .transpose()?;
        if root.needed.is_empty() && interpreter.is_none() && !a.has("unused") {
            writeln!(w, "\tstatically linked")?
        }
        let mut seen = HashSet::new();
        let mut definitions = HashMap::new();
        let mut refs = vec![];
        let mut direct = vec![];
        let mut queue = VecDeque::from([(path, root)]);
        while let Some((owner, lib)) = queue.pop_front() {
            if a.has("verbose") {
                write!(w, "\n\t")?;
                w.write_all(owner.as_os_str().as_bytes())?;
                writeln!(w, ":")?
            }
            for name in lib.exports {
                definitions.entry(name).or_insert_with(|| owner.clone());
            }
            for name in lib.imports {
                refs.push((owner.clone(), name))
            }
            let first = seen.is_empty();
            for name in lib.needed {
                if !seen.insert(name.clone()) {
                    continue;
                }
                let dep = Path::new(OsStr::from_bytes(&name));
                let mut found = None;
                let candidates = if name.contains(&b'/') {
                    vec![dep.to_owned()]
                } else {
                    lib.paths.iter().map(|p| p.join(dep)).collect()
                };
                for path in candidates {
                    if !path.is_file() {
                        continue;
                    }
                    let Ok(bytes) = std::fs::read(&path) else {
                        continue;
                    };
                    let Ok(child) = Elf::parse(&bytes) else {
                        continue;
                    };
                    if child.machine != e.machine || child.kind != 3 {
                        continue;
                    }
                    let childlib = inspect(&child, &path, &lib.inherited, a)?;
                    queue.push_back((path.clone(), childlib));
                    if first {
                        direct.push(path.clone())
                    }
                    found = Some(path);
                    break;
                }
                let loader = interpreter.is_some_and(|path| {
                    name == path || Some(name.as_slice()) == path.rsplit(|&b| b == b'/').next()
                });
                if !a.has("unused") && !loader {
                    write!(w, "\t")?;
                    w.write_all(&name)?;
                    write!(w, " => ")?;
                    w.write_all(
                        found
                            .as_ref()
                            .map_or(b"not found".as_slice(), |p| p.as_os_str().as_bytes()),
                    )?;
                    writeln!(w)?
                }
            }
        }
        if let Some(path) = interpreter.filter(|_| !a.has("unused")) {
            write!(w, "\t")?;
            w.write_all(path)?;
            writeln!(w)?;
        }
        let mut used = HashSet::new();
        for (owner, name) in refs {
            if let Some(path) = definitions.get(&name) {
                if *path != owner {
                    used.insert(path);
                }
            } else if !a.has("unused") {
                write!(w, "undefined symbol: ")?;
                w.write_all(&name)?;
                write!(w, "\t(")?;
                w.write_all(owner.as_os_str().as_bytes())?;
                writeln!(w, ")")?
            }
        }
        if a.has("unused") {
            direct.retain(|p| !used.contains(p));
            if !direct.is_empty() {
                writeln!(w, "Unused direct dependencies:")?;
                for p in direct {
                    write!(w, "\t")?;
                    w.write_all(p.as_os_str().as_bytes())?;
                    writeln!(w)?
                }
                return Err(bad(""));
            }
        }
        Ok(())
    })
}
