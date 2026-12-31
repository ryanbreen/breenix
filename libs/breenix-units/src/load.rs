//! Where units come from: the folders of systemd.unit(5) by the crate bu-unit, the links that hang one unit on
//! another, and the targets that init itself has.
use std::{
    collections::HashMap,
    fs,
    io::Read,
    os::unix::fs::MetadataExt,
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

pub struct Loader {
    root: PathBuf,
    units: Option<Units>,
    /// What the folders `NAME.wants` and the others hang on a unit.
    hooks: HashMap<String, Vec<(Dep, String)>>,
    /// The target that default.target is when no link says it.
    pub default: &'static str,
    usual: &'static str,
    /// The folders have a unit, or something that changes one.
    pub any: bool,
}

/// The bytes of a file that is one, and how to know it again.
pub fn read(path: &Path) -> Result<(Vec<u8>, u64, u64), String> {
    let wrong = |e: std::io::Error| format!("{}: {e}", path.display());
    // Opening something else, as a pipe, could wait for somebody.
    let data = fs::metadata(path).map_err(wrong)?;
    if !data.is_file() { return Err(format!("{}: not a file", path.display())); }
    let mut bytes = Vec::new();
    fs::File::open(path).and_then(|file| file.take(FILE + 1).read_to_end(&mut bytes)).map_err(wrong)?;
    if bytes.len() as u64 > FILE { return Err(format!("{}: larger than {FILE} bytes", path.display())); }
    Ok((bytes, stamp(&data), data.len()))
}

fn stamp(data: &fs::Metadata) -> u64 {
    (data.mtime() as u64).wrapping_mul(1_000_000_000).wrapping_add(data.mtime_nsec() as u64)
}

impl Loader {
    pub fn new(root: &Path, default: &'static str) -> Self {
        let mut loader = Self { root: root.into(), units: None, hooks: HashMap::new(), default, usual: default, any: false };
        loader.scan();
        loader
    }

    /// Look at the folders again.
    pub fn scan(&mut self) {
        let root = (self.root != Path::new("/")).then_some(self.root.as_path());
        self.units = Units::new(root, Scope::System).ok();
        self.hooks.clear();
        self.any = false;
        // A link to one of init's own targets leads nowhere, and still says which one.
        let link = FOLDERS.iter().find_map(|folder| fs::read_link(self.root.join(&folder[1..]).join("default.target")).ok());
        let chosen = link.as_deref().and_then(Path::file_name).and_then(|name| TARGETS.iter().find(|(known, _)| name == *known));
        self.default = chosen.map_or(self.usual, |(name, _)| name);
        for folder in FOLDERS {
            let folder = self.root.join(&folder[1..]);
            for entry in fs::read_dir(&folder).into_iter().flatten().flatten() {
                let Ok(name) = entry.file_name().into_string() else { continue };
                let hook = [(".wants", Dep::Wants), (".requires", Dep::Requires), (".upholds", Dep::Upholds)].into_iter()
                    .find_map(|(end, dep)| Some((name.strip_suffix(end)?, dep)));
                let Some((unit, dep)) = hook else {
                    self.any |= Name::new(name.strip_suffix(".d").unwrap_or(&name)).is_some();
                    continue;
                };
                for link in fs::read_dir(entry.path()).into_iter().flatten().flatten() {
                    // A link that leads to nothing on purpose takes one of the vendor's away.
                    let masked = fs::read_link(link.path()).is_ok_and(|to| to == Path::new("/dev/null"));
                    let name = link.file_name().into_string().ok().filter(|name| Name::new(name).is_some_and(|name| !name.is_template()));
                    let Some(name) = name.filter(|_| !masked) else { continue };
                    self.any = true;
                    self.hooks.entry(unit.into()).or_default().push((dep, name));
                }
            }
        }
    }

    /// A path of the system as init sees it.
    pub fn below(&self, path: &Path) -> PathBuf {
        self.root.join(path.strip_prefix("/").unwrap_or(path))
    }

    pub fn units(&self) -> Option<&Units> {
        self.units.as_ref()
    }

    /// Whether the name is masked. This reads no file.
    pub fn is_masked(&self, name: &str) -> bool {
        let files = || self.units.as_ref()?.files(&Name::new(name)?).err();
        self.any && matches!(files(), Some(Problem::Masked(_)))
    }

    pub fn has_file(&self, name: &str) -> bool {
        let file = || self.units.as_ref()?.files(&Name::new(name)?).ok();
        self.any && file().is_some()
    }

    /// Whether a unit has a file, or is one of init's own targets.
    pub fn has(&self, name: &str) -> bool {
        self.has_file(name) || builtin(name).is_some()
    }

    /// The unit of a name, with its real name. The log gets what is wrong with its files.
    pub fn load(&self, asked: &Name, facts: Facts, log: &mut dyn FnMut(String)) -> Definition {
        // Most machines have no unit files, and then no folder needs a look for each unit.
        let files = self.units.as_ref().filter(|_| self.any).map(|units| units.files(asked));
        let (mut found, files) = match files {
            Some(Ok(mut files)) => {
                let main = files.remove(0);
                let name = self.real_name(asked, &main);
                if name.kind() != asked.kind() {
                    return Definition::new(asked, Load::Error(format!("{asked} is a link to a unit of another type, {name}")));
                }
                if name != *asked { files = self.dropins(&name); }
                let mut found = Definition::new(&name, Load::Loaded);
                self.take(&mut found, &main, facts, log);
                found.file = Some(main);
                (found, files)
            }
            Some(Err(Problem::Masked(_))) => return Definition::new(asked, Load::Masked),
            Some(Err(Problem::Missing(_))) | None => {
                let default = (asked.as_str() == "default.target").then_some(self.default);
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
            Some(Err(problem)) => return Definition::new(asked, Load::Error(problem.to_string())),
        };
        for path in files.into_iter().take(DROPINS) {
            self.take(&mut found, &path, facts, log);
            found.dropins.push(path);
        }
        found.names.insert(asked.to_string());
        for name in [Some(found.name.clone()), found.name.template(), Some(asked.clone())].into_iter().flatten() { self.hook(&mut found, &name); }
        found.complete(log);
        found
    }

    fn dropins(&self, name: &Name) -> Vec<PathBuf> {
        let found = self.units.as_ref().filter(|_| self.any).map_or_else(Vec::new, |units| units.dropins(name));
        found.iter().map(|path| self.below(path)).collect()
    }

    fn hook(&self, found: &mut Definition, name: &Name) {
        for (dep, other) in self.hooks.get(name.as_str()).into_iter().flatten() { found.depend(*dep, other); }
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
        match read(path) {
            Ok((text, changed, length)) => {
                found.stamps.push((path.into(), changed, length));
                if found.file.is_none() { found.file = Some(path.into()); }
                found.read(path, &text, facts, log);
            }
            Err(why) => {
                log(why.clone());
                // Without its drop-in a unit would do something else than its files say.
                found.load = Load::Error(why);
            }
        }
    }

    /// Whether the files of a unit are other ones now, so that systemctl(1) says to reload.
    pub fn is_stale(&self, known: &Definition) -> bool {
        let changed = |(path, at, length): &(PathBuf, u64, u64)| {
            !fs::metadata(path).is_ok_and(|data| (stamp(&data), data.len()) == (*at, *length))
        };
        known.stamps.iter().any(changed) || known.load != Load::Masked && self.dropins(&known.name) != known.dropins
    }
}
