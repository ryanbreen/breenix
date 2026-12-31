//! Where units come from: the folders of systemd.unit(5) by the crate bu-unit, the links that hang one unit on
//! another, and the targets that init itself has.
//!
//! init itself opens none of these files: a folder can be on a disk or a share that does not answer. `look` reads
//! all of them, in a process of its own, and what it `Found` goes to init as bytes. From then on a unit is made from
//! what was found, until the next look.
use std::{
    cell::OnceCell,
    collections::{BTreeSet, HashMap, HashSet},
    ffi::OsStr,
    fs,
    io::Read,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

use bu_unit::{Name, Problem, Scope, Units};

use crate::{
    names::Facts,
    unit::{Definition, Dep, Load},
};

/// The folders in the order in which a file in one hides that in the next. bu-unit reads units from these too, and
/// has some for units that tools make while the system runs, which nothing here does.
pub const FOLDERS: [&str; 4] = ["/etc/systemd/system", "/run/systemd/system", "/usr/local/lib/systemd/system", "/usr/lib/systemd/system"];
/// The largest file that init reads. Those of real units have a few thousand bytes.
const FILE: u64 = 1 << 20;
/// The most drop-ins of one unit.
const DROPINS: usize = 64;
/// All files together. Those of a whole distribution are far below one of these megabytes.
const ALL: usize = 16 << 20;
/// The most that one look tells: so many names, drop-ins, and links in the folders `NAME.wants` and their like, and so
/// many bytes. init reads no more bytes than these, whoever sends them.
const ENTRIES: usize = 32_768;
pub const ANSWER: usize = 24 << 20;

/// The targets that are there without a file: the name, and what a file of it would say. A file of the same name
/// goes before it.
const TARGETS: [(&str, &str); 35] = [
    ("sysinit.target", "Description=System Initialization"),
    ("basic.target", "Description=Basic System\nRequires=sysinit.target\nAfter=sysinit.target\nWants=sockets.target timers.target\nAfter=sockets.target"),
    ("multi-user.target", "Description=Multi-User System\nRequires=basic.target\nAfter=basic.target rescue.target\nConflicts=rescue.target\nAllowIsolate=yes"),
    ("graphical.target", "Description=Graphical Interface\nRequires=multi-user.target\nAfter=multi-user.target rescue.target\nConflicts=rescue.target\nAllowIsolate=yes"),
    ("rescue.target", "Description=Rescue Mode\nRequires=sysinit.target\nAfter=sysinit.target\nAllowIsolate=yes"),
    ("emergency.target", "Description=Emergency Mode\nAllowIsolate=yes"),
    ("network-pre.target", "Description=Preparation for Network\nRefuseManualStart=yes"),
    ("network.target", "Description=Network\nAfter=network-pre.target\nRefuseManualStart=yes"),
    ("network-online.target", "Description=Network is Online\nAfter=network.target"),
    ("nss-lookup.target", "Description=Host and Network Name Lookups\nAfter=network.target\nRefuseManualStart=yes"),
    ("nss-user-lookup.target", "Description=User and Group Name Lookups\nRefuseManualStart=yes"),
    ("local-fs-pre.target", "Description=Preparation for Local File Systems\nRefuseManualStart=yes"),
    ("local-fs.target", "Description=Local File Systems\nAfter=local-fs-pre.target"),
    ("remote-fs-pre.target", "Description=Preparation for Remote File Systems\nRefuseManualStart=yes"),
    ("remote-fs.target", "Description=Remote File Systems\nAfter=remote-fs-pre.target shares.service"),
    ("sockets.target", "Description=Socket Units"),
    ("timers.target", "Description=Timer Units"),
    ("paths.target", "Description=Path Units"),
    ("slices.target", "Description=Slice Units"),
    ("swap.target", "Description=Swaps"),
    ("time-set.target", "Description=System Time Set\nRefuseManualStart=yes"),
    ("time-sync.target", "Description=System Time Synchronized\nAfter=time-set.target\nRefuseManualStart=yes"),
    ("getty.target", "Description=Login Prompts"),
    ("getty-pre.target", "Description=Preparation for Logins\nRefuseManualStart=yes"),
    ("cryptsetup.target", "Description=Local Encrypted Volumes"),
    ("integritysetup.target", "Description=Local Integrity Protected Volumes"),
    ("printer.target", "Description=Printer Support"),
    ("sound.target", "Description=Sound Card"),
    ("shutdown.target", "Description=System Shutdown\nDefaultDependencies=no\nRefuseManualStart=yes"),
    ("umount.target", "Description=Unmount All Filesystems\nDefaultDependencies=no\nRefuseManualStart=yes"),
    ("final.target", "Description=Late Shutdown Services\nDefaultDependencies=no\nRefuseManualStart=yes"),
    ("reboot.target", "Description=System Reboot\nDefaultDependencies=no\nAllowIsolate=yes"),
    ("poweroff.target", "Description=System Power Off\nDefaultDependencies=no\nAllowIsolate=yes"),
    ("halt.target", "Description=System Halt\nDefaultDependencies=no\nAllowIsolate=yes"),
    ("exit.target", "Description=Exit the Session\nDefaultDependencies=no\nRefuseManualStart=yes"),
];

/// Other names of those targets.
const ALIASES: [(&str, &str); 8] = [
    ("runlevel0.target", "poweroff.target"), ("runlevel1.target", "rescue.target"), ("runlevel2.target", "multi-user.target"),
    ("runlevel3.target", "multi-user.target"), ("runlevel4.target", "multi-user.target"), ("runlevel5.target", "graphical.target"),
    ("runlevel6.target", "reboot.target"), ("ctrl-alt-del.target", "reboot.target"),
];

/// What a target of init's own says, as the text of a file.
pub fn builtin(name: &str) -> Option<String> {
    TARGETS.iter().find(|(known, _)| *known == name).map(|(_, text)| format!("[Unit]\n{text}\n"))
}

pub fn builtins() -> impl Iterator<Item = &'static str> {
    TARGETS.iter().map(|(name, _)| *name)
}

/// The folders `NAME.wants` and the others hang units on another one.
const HOOKS: [(&str, Dep); 3] = [(".wants", Dep::Wants), (".requires", Dep::Requires), (".upholds", Dep::Upholds)];

/// The file behind a name.
#[derive(Clone, Debug, PartialEq, Eq)]
enum File {
    There(PathBuf),
    Masked,
    Missing,
    Wrong(String),
}

/// The text of a file, and how to know it again.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Text {
    bytes: Vec<u8>,
    changed: u64,
    length: u64,
    /// Everybody can read it.
    open: bool,
}

/// What a look at the folders of unit files has found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// Each name that a folder has: its file, and what adds to that.
    names: HashMap<String, (File, Vec<PathBuf>)>,
    texts: HashMap<PathBuf, Result<Text, String>>,
    /// What the folders `NAME.wants` and the others hang on a unit.
    hooks: HashMap<String, Vec<(Dep, String)>>,
    /// The target of init's own that default.target is a link to.
    default: Option<String>,
}

pub struct Loader {
    root: PathBuf,
    found: Found,
    usual: &'static str,
    /// The folders as they are now, for who may wait for them.
    now: OnceCell<Option<Units>>,
}

fn read(root: &Path, path: &Path) -> Result<Text, String> {
    let wrong = |e: std::io::Error| format!("{}: {e}", path.display());
    // Opening something else, as a pipe, could wait for somebody.
    let data = fs::metadata(path).map_err(wrong)?;
    if !data.is_file() { return Err(format!("{}: not a file", path.display())); }
    let mut bytes = Vec::new();
    fs::File::open(path).and_then(|file| file.take(FILE + 1).read_to_end(&mut bytes)).map_err(wrong)?;
    if bytes.len() as u64 > FILE { return Err(format!("{}: larger than {FILE} bytes", path.display())); }
    Ok(Text { bytes, changed: stamp(&data), length: data.len(), open: data.mode() & 0o004 != 0 && is_reached(root, path) })
}

/// Whether everybody can enter each folder from the root to a file, by its name and by where its links lead.
fn is_reached(root: &Path, path: &Path) -> bool {
    let enters = |root: &Path, path: &Path| {
        path.ancestors().skip(1).take_while(|folder| folder.starts_with(root)).all(|folder| fs::metadata(folder).is_ok_and(|folder| folder.mode() & 0o001 != 0))
    };
    enters(root, path) && fs::canonicalize(root).is_ok_and(|root| fs::canonicalize(path).is_ok_and(|path| enters(&root, &path)))
}

fn stamp(data: &fs::Metadata) -> u64 {
    (data.mtime() as u64).wrapping_mul(1_000_000_000).wrapping_add(data.mtime_nsec() as u64)
}

fn units_below(root: &Path) -> Option<Units> {
    Units::new((root != Path::new("/")).then_some(root), Scope::System).ok()
}

/// What a look has found so far, against its limits.
struct Count {
    entries: usize,
    bytes: usize,
}

impl Count {
    fn add(&mut self, entries: usize, bytes: usize) -> Result<(), String> {
        self.entries += entries;
        // `to_bytes` has less than 64 bytes of its own around each of these.
        self.bytes += bytes + 64;
        if self.entries > ENTRIES { return Err(format!("there are more than {ENTRIES} units, drop-ins, and links")); }
        if self.bytes > ANSWER { return Err(format!("they are more than {ANSWER} bytes together")); }
        Ok(())
    }
}

/// Read all unit files of the system below `root`. This takes as long as the disk does. Beyond its limits a look has no
/// result, but the reason.
pub fn look(root: &Path) -> Result<Found, String> {
    let mut found = Found::default();
    let mut count = Count { entries: 0, bytes: 64 };
    // A link to one of init's own targets leads nowhere, and still says which one.
    let link = FOLDERS.iter().find_map(|folder| fs::read_link(root.join(&folder[1..]).join("default.target")).ok());
    let chosen = link.as_deref().and_then(Path::file_name).and_then(|name| TARGETS.iter().find(|(known, _)| name == *known));
    found.default = chosen.map(|(name, _)| name.to_string());
    let mut names = BTreeSet::new();
    let mut links = HashSet::new();
    for folder in FOLDERS {
        for entry in fs::read_dir(root.join(&folder[1..])).into_iter().flatten().flatten() {
            let Ok(name) = entry.file_name().into_string() else { continue };
            let Some((unit, dep)) = HOOKS.into_iter().find_map(|(end, dep)| Some((name.strip_suffix(end)?, dep))) else {
                if let Some(name) = Name::new(name.strip_suffix(".d").unwrap_or(&name)) {
                    count.add(usize::from(!names.contains(&name)), name.as_str().len())?;
                    names.insert(name);
                }
                continue;
            };
            for link in fs::read_dir(entry.path()).into_iter().flatten().flatten() {
                // Another file says nothing here.
                let Ok(to) = fs::read_link(link.path()) else { continue };
                let name = link.file_name().into_string().ok().filter(|name| Name::new(name).is_some());
                let Some(name) = name else { continue };
                count.add(1, unit.len() + name.len())?;
                // A link that leads to nothing on purpose takes the one of that name in the next folders away.
                if !links.insert((unit.to_owned(), dep, name.clone())) || to == Path::new("/dev/null") { continue; }
                found.hooks.entry(unit.into()).or_default().push((dep, name));
            }
        }
    }
    // Most machines have no unit files, and then nothing else is looked for.
    let Some(units) = Some(names).filter(|names| !names.is_empty()).and_then(|names| Some((units_below(root)?, names))) else { return Ok(found) };
    let (units, names) = units;
    let mut size = 0;
    for name in names {
        let file = match units.files(&name) {
            Ok(files) => files.into_iter().next().map_or(File::Missing, File::There),
            Err(Problem::Masked(_)) => File::Masked,
            Err(Problem::Missing(_)) => File::Missing,
            Err(problem) => File::Wrong(problem.to_string()),
        };
        let mut dropins: Vec<PathBuf> = units.dropins(&name).iter().map(|path| below(root, path)).collect();
        dropins.truncate(DROPINS);
        let own = match &file { File::There(path) => Some(path), _ => None };
        count.add(0, match &file { File::There(path) => path.as_os_str().len(), File::Wrong(why) => why.len(), _ => 0 })?;
        for path in &dropins { count.add(1, path.as_os_str().len())?; }
        for path in own.into_iter().chain(&dropins) {
            if found.texts.contains_key(path) { continue; }
            let text = if size > ALL { Err(format!("{}: the unit files are more than {ALL} bytes together", path.display())) } else { read(root, path) };
            size += text.as_ref().map_or(0, |text| text.bytes.len());
            count.add(0, path.as_os_str().len() + text.as_ref().map_or_else(String::len, |text| text.bytes.len()))?;
            found.texts.insert(path.clone(), text);
        }
        found.names.insert(name.to_string(), (file, dropins));
    }
    Ok(found)
}

/// A path of the system as this process sees it.
fn below(root: &Path, path: &Path) -> PathBuf {
    root.join(path.strip_prefix("/").unwrap_or(path))
}

/// Byte strings one after the other, each with its length before it.
struct Words<'a>(&'a [u8]);

impl<'a> Words<'a> {
    fn next(&mut self) -> Option<&'a [u8]> {
        let (length, rest) = self.0.split_first_chunk::<4>()?;
        let word;
        (word, self.0) = rest.split_at_checked(u32::from_le_bytes(*length) as usize)?;
        Some(word)
    }
    fn text(&mut self) -> Option<String> {
        String::from_utf8(self.next()?.to_vec()).ok()
    }
    fn path(&mut self) -> Option<PathBuf> {
        Some(OsStr::from_bytes(self.next()?).into())
    }
    fn number(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.next()?.try_into().ok()?))
    }
}

fn put(out: &mut Vec<u8>, word: &[u8]) {
    out.extend((word.len() as u32).to_le_bytes());
    out.extend(word);
}

/// What a look has to tell, for the process that asked for it.
pub fn answer(look: Result<Found, String>) -> Vec<u8> {
    look.map_or_else(|why| { let mut out = Vec::new(); put(&mut out, b"refused"); put(&mut out, why.as_bytes()); out }, |found| found.to_bytes())
}

impl Found {
    /// The folders have a unit, or something that changes one.
    pub fn any(&self) -> bool {
        !self.names.is_empty() || !self.hooks.is_empty()
    }

    /// As one process tells it to another.
    fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let number = |out: &mut Vec<u8>, number: u64| put(out, &number.to_le_bytes());
        if let Some(name) = &self.default { put(&mut out, b"default"); put(&mut out, name.as_bytes()); }
        for (unit, hooks) in &self.hooks {
            for (dep, name) in hooks {
                put(&mut out, b"hook");
                put(&mut out, unit.as_bytes());
                number(&mut out, HOOKS.iter().position(|(_, known)| known == dep).unwrap_or(0) as u64);
                put(&mut out, name.as_bytes());
            }
        }
        for (name, (file, dropins)) in &self.names {
            put(&mut out, b"name");
            put(&mut out, name.as_bytes());
            let (kind, what): (&[u8], &[u8]) = match file {
                File::There(path) => (b"there", path.as_os_str().as_bytes()),
                File::Masked => (b"masked", b""),
                File::Missing => (b"missing", b""),
                File::Wrong(why) => (b"wrong", why.as_bytes()),
            };
            put(&mut out, kind);
            put(&mut out, what);
            number(&mut out, dropins.len() as u64);
            for path in dropins { put(&mut out, path.as_os_str().as_bytes()); }
        }
        for (path, text) in &self.texts {
            put(&mut out, if text.is_ok() { b"text" } else { b"none" });
            put(&mut out, path.as_os_str().as_bytes());
            match text {
                Ok(text) => {
                    for word in [text.changed, text.length, text.open.into()] { number(&mut out, word); }
                    put(&mut out, &text.bytes);
                }
                Err(why) => put(&mut out, why.as_bytes()),
            }
        }
        put(&mut out, b"end");
        out
    }

    /// The other end of `answer`: what was found, or why there is nothing.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let mut words = Words(bytes);
        if let (Some(b"refused"), Some(why)) = (words.next(), words.text()) { return Err(why); }
        Self::whole(bytes).ok_or_else(|| "the process that reads them ended early".into())
    }

    fn whole(bytes: &[u8]) -> Option<Self> {
        let (mut found, mut words) = (Self::default(), Words(bytes));
        loop {
            match words.next()? {
                b"default" => found.default = Some(words.text()?),
                b"hook" => {
                    let unit = words.text()?;
                    let (_, dep) = *HOOKS.get(words.number()? as usize)?;
                    found.hooks.entry(unit).or_default().push((dep, words.text()?));
                }
                b"name" => {
                    let name = words.text()?;
                    let file = match words.next()? {
                        b"there" => File::There(words.path()?),
                        b"wrong" => File::Wrong(words.text()?),
                        kind => { words.next()?; if kind == b"masked" { File::Masked } else { File::Missing } }
                    };
                    let dropins = (0..words.number()?).map(|_| words.path()).collect::<Option<_>>()?;
                    found.names.insert(name, (file, dropins));
                }
                b"text" => {
                    let path = words.path()?;
                    let (changed, length, open) = (words.number()?, words.number()?, words.number()? != 0);
                    found.texts.insert(path, Ok(Text { bytes: words.next()?.to_vec(), changed, length, open }));
                }
                b"none" => { found.texts.insert(words.path()?, Err(words.text()?)); }
                b"end" => return Some(found),
                _ => return None,
            }
        }
    }

    /// The file of a name, or that of its template, and what adds to it.
    fn of(&self, name: &Name) -> Option<&(File, Vec<PathBuf>)> {
        self.names.get(name.as_str()).or_else(|| self.names.get(name.template()?.as_str()))
    }
}

impl Loader {
    pub fn new(root: &Path, usual: &'static str, found: Found) -> Self {
        Self { root: root.into(), found, usual, now: OnceCell::new() }
    }

    /// Go by another look from now on.
    pub fn renew(&mut self, found: Found) {
        self.found = found;
        self.now = OnceCell::new();
    }

    /// The folders as they are now, for a process that may wait.
    pub fn look(&self) -> Result<Found, String> {
        look(&self.root)
    }

    pub fn any(&self) -> bool {
        self.found.any()
    }

    /// The target that default.target is when no file says it.
    pub fn default(&self) -> &str {
        self.found.default.as_deref().unwrap_or(self.usual)
    }

    /// Whether default.target is a link to one of init's own targets.
    pub fn is_default_own(&self) -> bool {
        self.found.default.is_some()
    }

    /// A path of the system as init sees it.
    pub fn below(&self, path: &Path) -> PathBuf {
        below(&self.root, path)
    }

    /// A path that init sees as the system has it.
    pub fn above(&self, path: &Path) -> PathBuf {
        path.strip_prefix(&self.root).map_or_else(|_| path.into(), |below| Path::new("/").join(below))
    }

    /// The folders as they are at this moment, for a process that may wait.
    pub fn units(&self) -> Option<&Units> {
        self.now.get_or_init(|| units_below(&self.root)).as_ref()
    }

    pub fn is_masked(&self, name: &str) -> bool {
        Name::new(name).is_some_and(|name| matches!(self.found.of(&name), Some((File::Masked, _))))
    }

    pub fn has_file(&self, name: &str) -> bool {
        Name::new(name).is_some_and(|name| matches!(self.found.of(&name), Some((File::There(_), _))))
    }

    /// Whether a unit has a file, or is one of init's own targets.
    pub fn has(&self, name: &str) -> bool {
        self.has_file(name) || builtin(name).is_some()
    }

    /// The unit of a name, with its real name. The log gets what is wrong with its files.
    pub fn load(&self, asked: &Name, facts: Facts, log: &mut dyn FnMut(String)) -> Definition {
        let (mut found, files) = match self.found.of(asked).map(|(file, _)| file) {
            Some(File::There(main)) => {
                let name = self.real_name(asked, main);
                if name.kind() != asked.kind() {
                    return Definition::new(asked, Load::Error(format!("{asked} is a link to a unit of another type, {name}")));
                }
                // The link of a template leads an instance to one that can have a file of its own.
                let own = self.found.names.get(name.as_str()).and_then(|(file, _)| match file { File::There(path) => Some(path), _ => None });
                let main = own.unwrap_or(main);
                let mut found = Definition::new(&name, Load::Loaded);
                self.take(&mut found, main, facts, log);
                found.file = Some(main.clone());
                (found, self.dropins(&name))
            }
            Some(File::Masked) => return Definition::new(asked, Load::Masked),
            Some(File::Missing) | None => {
                let default = (asked.as_str() == "default.target").then_some(self.default());
                let other = default.or_else(|| ALIASES.iter().find(|(name, _)| *name == asked.as_str()).map(|(_, to)| *to));
                if let Some(other) = other.and_then(Name::new) {
                    let mut found = self.load(&other, facts, log);
                    found.names.insert(asked.to_string());
                    self.hook(&mut found, asked);
                    return found;
                }
                let Some(text) = builtin(asked.as_str()) else { return Definition::new(asked, Load::Missing) };
                let mut found = Definition::new(asked, Load::Loaded);
                found.read(Path::new(asked.as_str()), text.as_bytes(), facts, log);
                (found, self.dropins(asked))
            }
            Some(File::Wrong(why)) => return Definition::new(asked, Load::Error(why.clone())),
        };
        for path in files {
            self.take(&mut found, &path, facts, log);
            found.dropins.push(path);
        }
        found.names.insert(asked.to_string());
        for name in [Some(found.name.clone()), found.name.template(), Some(asked.clone())].into_iter().flatten() { self.hook(&mut found, &name); }
        found.complete(log);
        found
    }

    fn dropins(&self, name: &Name) -> Vec<PathBuf> {
        self.found.of(name).map_or_else(Vec::new, |(_, dropins)| dropins.clone())
    }

    /// What the links in the folders of `name` hang on the unit. One to a template stands for the instance that the unit
    /// itself is of, and for one with the unit's name if it is of none.
    fn hook(&self, found: &mut Definition, name: &Name) {
        for (dep, other) in self.found.hooks.get(name.as_str()).into_iter().flatten() {
            let template = Name::new(other).filter(Name::is_template);
            let own = template.and_then(|template| template.with(found.name.instance().unwrap_or(found.name.prefix())));
            found.depend(*dep, own.as_ref().map_or(other, Name::as_str));
        }
    }

    /// An alias has a file with another name in one of the folders. The file of a template is that of each instance,
    /// and one that a link brings in from elsewhere has the name of the link.
    fn real_name(&self, asked: &Name, file: &Path) -> Name {
        let inside = FOLDERS.iter().any(|folder| file.parent() == Some(&self.root.join(&folder[1..])));
        let own = file.file_name().and_then(|name| name.to_str()).and_then(Name::new).filter(|_| inside);
        let own = own.and_then(|own| if own.is_template() { asked.instance().and_then(|instance| own.with(instance)) } else { Some(own) });
        own.unwrap_or_else(|| asked.clone())
    }

    fn take(&self, found: &mut Definition, path: &Path, facts: Facts, log: &mut dyn FnMut(String)) {
        let absent = || Err(format!("{}: not read", path.display()));
        match self.found.texts.get(path).cloned().unwrap_or_else(absent) {
            Ok(text) => {
                found.stamps.push((path.into(), text.changed, text.length));
                found.open &= text.open;
                if found.file.is_none() { found.file = Some(path.into()); }
                found.read(path, &text.bytes, facts, log);
            }
            Err(why) => {
                log(why.clone());
                // Without its drop-in a unit would do something else than its files say.
                (found.load, found.open) = (Load::Error(why), false);
            }
        }
    }

    /// Whether the files of a unit are other ones now, so that systemctl(1) says to reload. For a process that may wait.
    pub fn is_stale(&self, known: &Definition) -> bool {
        let changed = |(path, at, length): &(PathBuf, u64, u64)| {
            !fs::metadata(path).is_ok_and(|data| (stamp(&data), data.len()) == (*at, *length))
        };
        let mut dropins: Vec<PathBuf> = self.units().map_or_else(Vec::new, |units| units.dropins(&known.name).iter().map(|path| self.below(path)).collect());
        dropins.truncate(DROPINS);
        known.stamps.iter().any(changed) || known.load != Load::Masked && dropins != known.dropins
    }
}
