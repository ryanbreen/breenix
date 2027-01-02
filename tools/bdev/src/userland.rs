//! Update a box's userland in place, from a Breenix commit, a Wonderland one, one of Gus Kit, and one of BreenGL. The
//! programs are built and laid out in a directory on the Mac, a whole userland by the image's own recipe
//! up to where that makes the image. The files and links that differ from the box's /bin, /sbin,
//! /usr, and /lib are renamed into the running root. The kernel keeps running, so a sync warns when
//! its Breenix commit changes the kernel's inputs.

pub(super) mod test_files;

use super::{checked, git, git_state, toolchain_arch, toolchain_id, BoxPaths, Metadata};
use super::{BREENGEL, GUSKIT, GUSKIT_APP, TOOLCHAIN, USAGE, WONDERLAND, WORKSPACES};
use crate::testing;
use bsync::Result;
use libjson::{json, FromJson, ToJson, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use test_files::Ours;

const STATE: &str = "/var/lib/btest";
/// Beside btest's installed.json, whose readers expect one history per package.
const RECORD: &str = "userland-sync.json";
const PENDING: &str = "userland-sync.next";
/// Where a sync's new files wait, with the sync's time after it. /var can be another mount
/// than the programs, and neither a link nor a rename crosses mounts.
const STAGE: &str = "/usr/lib/.userland-sync-";
/// Where a sync moves what the box no longer has: a folder for each sync, and in it the whole
/// path. Only root enters it, because an old program can be setuid.
const RETIRED: &str = "/var/lib/breenix/retired";
/// The same at the top of a mount that does not hold that one, because a rename stays on its mount.
const TOP_RETIRED: &str = "/.breenix-retired";
/// Folders that can be a mount of their own, whose links are looked at as those on / are.
const SYSTEM_FOLDERS: [&str; 9] =
    ["/bin", "/etc", "/lib", "/opt", "/root", "/sbin", "/srv", "/usr", "/var"];
/// With more folders of retired files, a sync says how to remove them. It never does so itself.
const RETIRED_FOLDERS: usize = 3;
const TOOLS: &str = "/bin:/usr/bin:/sbin:/usr/sbin";
/// sshd allows passwords, and root with a key, where this file does not say no.
const SSHD: &str = "/usr/sbin/sshd";
const SSHD_CONFIG: &str = "/etc/ssh/sshd_config";
const SSHD_DEFAULT: &str = include_str!("../../../libs/libbreenix/src/ssh/sshd_config");
const ROOTS: [&str; 3] = ["/bin", "/sbin", "/usr"];
/// The defaults that a start of the box brings into /etc, and the program that does so at any time.
const FACTORY: &str = "/usr/share/factory/etc";
const ETC_RECONCILE: &str = "/sbin/etc-reconcile";
/// The defaults that hold accounts. A root that outlives its images has its own, which no start changes.
const ACCOUNTS: [&str; 3] = ["passwd", "group", "shadow"];
/// Records of the image itself: its generation, inventory, and selected toolchain.
const IMAGE_RECORDS: &str = "/usr/lib/breenix";
/// The one that names the Wonderland commit of the image's programs.
const GENERATION: &str = "/usr/lib/breenix/userspace-generation.json";
/// The one that names the Breenix commit of a paired image's programs.
const INVENTORY: &str = "/usr/lib/breenix/userland.json";
/// Where the programs that are not on PATH are: here, and Breenix's own in breenix below it.
const PRIVATE: &str = "/usr/libexec";
/// A command belongs in one of these. PATH lists several, so a moved command's old copy goes.
const COMMANDS: [&str; 4] = ["/bin", "/sbin", "/usr/bin", "/usr/sbin"];
/// Images from before DEV-559 hold BusyBox: its name on PATH, and the libc suite's corpus
/// directory, where it has a hard link for each applet. A whole sync removes both.
const OLD_BUSYBOX: &str = "/bin/busybox";
const OLD_CORPUS: &str = "/usr/libexec/breenix/libc/bin";
/// The order of text in each language, which sort, ls, and the shells read when they run. It
/// is data, so no build names it, and each sync compares it by itself.
pub(super) const ORDERS: &str = "/usr/share/wonderland/orders";
/// Its place in the checkout. An older Wonderland has none.
const ORDERS_SOURCE: &str = "userland/data/collation/orders";
/// The fonts, which programs read when they run too: each sync brings those that the box lacks
/// or has otherwise.
pub(super) const FONTS: &str = "/usr/share/fonts";
const FONTS_SOURCE: &str = "fonts";
/// The license texts, and the script that says which file of the checkout each is.
pub(super) const LICENSES: &str = "/usr/share/doc";
const LICENSES_SOURCE: &str = "scripts/licenses.py";
/// The root certificates, the script that makes the file, and the name that programs know it by.
pub(super) const CERTIFICATES: &str = "/usr/share/ca-certificates/ca-certificates.crt";
const CERTIFICATES_SOURCE: &str = "scripts/ca-certificates.py";
const CERTIFICATES_LINK: &str = "/etc/ssl/certs/ca-certificates.crt";

/// The manual pages with their index, and the script that lays them out. They are the system's, as its
/// programs are, and /usr/local/share/man is for the machine's own.
pub(super) const MANUALS: &str = "/usr/share/man";
const MANUALS_SOURCE: &str = "scripts/manuals.py";

/// The shared C library and the loader that maps it. Programs of the box's own compiler use
/// them. A sync of the whole userland builds both, and one of these names builds them alone.
pub(super) const LIBRARIES: [&str; 2] = ["/lib/libc.so", "/lib/ld-breenix.so"];

/// What the boot image holds besides the userland: the kernel, the files it compiles
/// from outside kernel/, its linker and assembler, the x86 boot configuration, and the
/// R240's boot manager. A test compares the list with the kernel's sources.
pub(super) const IMAGE_INPUTS: [&str; 34] = [
    "kernel",
    "libs/arm64-boot-contract",
    "libs/breengel-abi",
    "libs/breenix-logo",
    "libs/console-font",
    "libs/gpu-abi",
    "libs/input-abi",
    "libs/libpixcheck",
    "libs/screen-capture",
    "libs/ufs-abi",
    "libs/libbreenix/src/auxv.rs",
    "libs/libbreenix/src/clock_page.rs",
    "libs/libbreenix/src/clock_slew.rs",
    "libs/libbreenix/src/console_font.rs",
    "libs/libbreenix/src/console_ioctl.rs",
    "libs/libbreenix/src/crypto/md5.rs",
    "libs/libbreenix/src/crypto/sha256.rs",
    "libs/libbreenix/src/kd.rs",
    "libs/libbreenix/src/programs.rs",
    "aarch64-breenix-kernel.json",
    ".cargo",
    "rust-toolchain.toml",
    "scripts/kernel-link.sh",
    "toolchain/bas",
    "toolchain/bobj",
    "toolchain/rust-host/e6",
    "docs/gui/provenance/kepler-toolchain.sha256.json",
    "scripts/metal/efi-stub",
    "tools/frame-proofs/src",
    "build.rs",
    "docs/boot-path.json",
    "docs/metal/boot-path.json",
    "tools/breenix-runs/Sources/BreenixRuns/Resources/boot-stages-aarch64.json",
    "tools/breenix-runs/Sources/BreenixRuns/Resources/boot-stages-x86_64.json",
];

/// A record says which it is in a member `kind`, by the name in lower case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Node {
    File {
        sha256: String,
        size: u64,
        mode: String,
        uid: u32,
        gid: u32,
    },
    Link {
        target: String,
    },
    Dir {
        mode: String,
        uid: u32,
        gid: u32,
    },
    Other,
}

/// Stands for byte 0x00 of a name that is not UTF-8. Records and the Mac's file system
/// need text, so each byte that is not part of a character becomes a private-use one.
const RAW: u32 = 0xe000;

/// The text for a name's bytes.
pub(super) fn name_text(bytes: &[u8]) -> String {
    let raw = |byte: &u8| char::from_u32(RAW + u32::from(*byte)).expect("private-use character");
    let mut text = String::new();
    for chunk in bytes.utf8_chunks() {
        for character in chunk.valid().chars() {
            // A name's own private-use character would read back as a byte.
            if (RAW + 0x80..=RAW + 0xff).contains(&u32::from(character)) {
                text.extend(
                    character
                        .encode_utf8(&mut [0; 4])
                        .as_bytes()
                        .iter()
                        .map(raw),
                );
            } else {
                text.push(character);
            }
        }
        text.extend(chunk.invalid().iter().map(raw));
    }
    text
}

/// The bytes that `name_text` stands for.
pub(super) fn name_bytes(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len());
    for character in text.chars() {
        match u32::from(character).checked_sub(RAW) {
            Some(byte @ 0x80..=0xff) => bytes.push(byte as u8),
            _ => bytes.extend(character.encode_utf8(&mut [0; 4]).bytes()),
        }
    }
    bytes
}

/// What is at a path, and the inode that holds it: hard links to one file share it.
/// On the box it is the device and inode, in a build the Mac's inode number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub inode: String,
    pub node: Node,
}

/// Absolute path on the box to what is there.
pub(super) type Tree = BTreeMap<String, Entry>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Change {
    pub name: String,
    pub path: String,
    pub old: Option<Entry>,
    pub new: Option<Entry>,
}

/// The booted system: the commit it was built from and the source of its / mount.
/// The records of a system that another image has replaced no longer apply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Image {
    pub commit: String,
    pub root: String,
}

#[derive(Clone, Debug)]
pub(super) struct Sync {
    pub commit: String,
    /// The box's userland commit before this sync, which it is still at if the sync stopped.
    pub previous_commit: Option<String>,
    pub time_unix_ms: u64,
    /// The Wonderland commit of this sync's programs.
    pub wonderland: String,
    /// The Gus Kit commit, unless this Breenix is from before Gus Kit had a repository of its own.
    pub guskit: Option<String>,
    /// The BreenGL commit, unless this Breenix is from before BreenGL had one.
    pub breengel: Option<String>,
    /// The programs this sync is limited to, and the paths of the text orders and fonts that go too.
    /// Such a sync leaves the box's commit alone.
    pub only: Vec<String>,
    pub changes: Vec<Change>,
}

impl Sync {
    /// The directory that this sync creates, and removes when it ends.
    pub fn directory(&self) -> String {
        format!("{STAGE}{}", self.time_unix_ms)
    }

    fn new_file(&self, index: usize) -> String {
        format!("{}/new-{index}", self.directory())
    }

    /// The name of the folder for what this sync retires: its time in UTC, and its commit.
    pub fn retired_name(&self) -> String {
        let commit: String = self.commit.chars().take(12).collect();
        format!("{}-{commit}", utc(self.time_unix_ms / 1000))
    }
}

#[derive(Clone, Debug)]
pub(super) struct Record {
    pub image: Image,
    /// The Breenix commit the whole userland is at, if the box says it.
    pub commit: Option<String>,
    /// The Wonderland commit of each program that `programs` does not list.
    pub wonderland: Option<String>,
    /// The commit of a Gus Kit that `programs` does not list.
    pub guskit: Option<String>,
    /// The commit of the BreenGL that each program is built with which `programs` does not list.
    pub breengel: Option<String>,
    /// The commit of the defaults of /etc, once a sync has brought them into /etc and said it.
    pub factory: Option<String>,
    /// The commit of the defaults that are on the box, but that no reconciliation has brought into /etc yet.
    pub outstanding: Option<String>,
    pub programs: BTreeMap<String, Program>,
    pub syncs: Vec<Sync>,
}

/// A process that still runs files which are no longer at their names.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Outdated {
    pub pid: u32,
    pub name: String,
    pub files: Vec<String>,
}

/// What a program on the box was built from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Program {
    pub wonderland: String,
    /// Gus Kit's own commit, and none for another program.
    pub guskit: Option<String>,
    /// The commit of the BreenGL that it was built with.
    pub breengel: Option<String>,
    /// The Breenix commit that it was built from, if that does not have all of the record's.
    pub breenix: Option<String>,
    pub version: String,
}

type Read<T> = std::result::Result<T, libjson::Error>;

read_from_json! {
    Change { name, path, old, new }
    Image { commit, root }
    Program { wonderland, guskit, breengel, breenix, version }
}

write_to_json! {
    Change { name, path, old, new }
    Image { commit, root }
    Record { image, commit, wonderland, guskit, breengel, factory, outstanding, programs, syncs }
    Outdated { pid, name, files }
}

/// The node's members are the entry's own.
impl FromJson for Entry {
    fn from_json(mut value: Value) -> Read<Self> {
        let node = match value.take::<String>("kind")?.as_str() {
            "file" => Node::File {
                sha256: value.take("sha256")?,
                size: value.take("size")?,
                mode: value.take("mode")?,
                uid: value.take("uid")?,
                gid: value.take("gid")?,
            },
            "link" => Node::Link {
                target: value.take("target")?,
            },
            "dir" => Node::Dir {
                mode: value.take("mode")?,
                uid: value.take("uid")?,
                gid: value.take("gid")?,
            },
            "other" => Node::Other,
            kind => return Err(libjson::Error::new(format!("an entry of unknown kind {kind}"))),
        };
        Ok(Self {
            inode: value.take("inode")?,
            node,
        })
    }
}

impl ToJson for Entry {
    fn to_json(&self) -> Value {
        let inode = &self.inode;
        match &self.node {
            Node::File {
                sha256,
                size,
                mode,
                uid,
                gid,
            } => json!({
                "kind": "file", "inode": inode, "sha256": sha256, "size": size,
                "mode": mode, "uid": uid, "gid": gid,
            }),
            Node::Link { target } => json!({"kind": "link", "inode": inode, "target": target}),
            Node::Dir { mode, uid, gid } => {
                json!({"kind": "dir", "inode": inode, "mode": mode, "uid": uid, "gid": gid})
            }
            Node::Other => json!({"kind": "other", "inode": inode}),
        }
    }
}

impl ToJson for Program {
    fn to_json(&self) -> Value {
        let mut program = json!({"wonderland": self.wonderland, "version": self.version});
        if let Some(commit) = &self.guskit {
            program["guskit"] = json!(commit);
        }
        if let Some(commit) = &self.breengel {
            program["breengel"] = json!(commit);
        }
        if let Some(commit) = &self.breenix {
            program["breenix"] = json!(commit);
        }
        program
    }
}

/// Records from before the commands came from Wonderland's checkout say nothing of it.
impl FromJson for Sync {
    fn from_json(mut value: Value) -> Read<Self> {
        Ok(Self {
            commit: value.take("commit")?,
            previous_commit: value.take("previousCommit")?,
            time_unix_ms: value.take("timeUnixMs")?,
            wonderland: value.take::<Option<_>>("wonderland")?.unwrap_or_default(),
            guskit: value.take("guskit")?,
            breengel: value.take("breengel")?,
            only: value.take("only")?,
            changes: value.take("changes")?,
        })
    }
}

impl ToJson for Sync {
    fn to_json(&self) -> Value {
        json!({
            "commit": self.commit,
            "previousCommit": self.previous_commit,
            "timeUnixMs": self.time_unix_ms,
            "wonderland": self.wonderland,
            "guskit": self.guskit,
            "breengel": self.breengel,
            "only": self.only,
            "changes": self.changes,
        })
    }
}

impl FromJson for Record {
    fn from_json(mut value: Value) -> Read<Self> {
        Ok(Self {
            image: value.take("image")?,
            commit: value.take("commit")?,
            wonderland: value.take("wonderland")?,
            guskit: value.take("guskit")?,
            breengel: value.take("breengel")?,
            factory: value.take("factory")?,
            outstanding: value.take("outstanding")?,
            programs: value.take::<Option<_>>("programs")?.unwrap_or_default(),
            syncs: value.take("syncs")?,
        })
    }
}

/// A program in the checkout: its version, and the directories and other files it is built from.
pub(super) struct Source {
    pub version: String,
    pub inputs: BTreeSet<String>,
}

/// What breengel.toml names in a Breenix commit: the BreenGL that it draws with.
pub(super) fn pinned(repo: &Path, commit: &str) -> Option<String> {
    let text = git(repo, &["show", &format!("{commit}:breengel.toml")]).ok()?;
    let text = String::from_utf8(text).ok()?;
    let commit = text.lines().find_map(|line| line.strip_prefix("commit = \"")?.strip_suffix('"'));
    commit.map(str::to_owned)
}

/// The files that differ between two commits of BreenGL in `paths`, without its tests and its documents.
fn drawing_changes(breengel: &Path, from: &str, to: &str, paths: &[&str]) -> Result<Vec<String>> {
    let args = ["diff", "--name-only", "--no-renames", "-z", from, to, "--"];
    let others = [":(exclude)*/tests/*", ":(exclude)*.md", ":(exclude)*Cargo.lock"];
    let files = String::from_utf8(git(breengel, &[&args[..], paths, &others].concat())?)?;
    Ok(files.split_terminator('\0').map(str::to_owned).collect())
}

/// What the kernel takes of BreenGL and differs between two commits of it, or its pin if that cannot be read.
fn image_drawing_changes(repo: &Path, from: &str, to: &str) -> Vec<String> {
    let mut places: Vec<_> = env::var_os("BREENGEL").map(PathBuf::from).into_iter().collect();
    places.push(repo.join(BREENGEL));
    if let Ok(common) = git(repo, &["rev-parse", "--path-format=absolute", "--git-common-dir"]) {
        let common = PathBuf::from(String::from_utf8_lossy(&common).trim_end());
        places.extend(common.ancestors().nth(2).map(|above| above.join("breengel")));
    }
    let inputs = ["crates/console-font", "crates/libpixcheck", "crates/stream"];
    let found = places.iter().filter(|place| place.exists()).find_map(|place| {
        drawing_changes(place, from, to, &inputs).ok()
    });
    found.map_or_else(
        || vec!["breengel.toml".into()],
        |files| files.iter().map(|path| format!("breengel/{path}")).collect(),
    )
}

/// The paths that differ between two commits and that a sync does not send. `breengel` is the commit of BreenGL that
/// the second is built with, if that is not the one it names.
pub(super) fn image_changes(repo: &Path, base: &str, target: &str, breengel: Option<&str>) -> Result<Vec<String>> {
    let mut args = vec![
        "diff",
        "--name-only",
        "--no-renames",
        "-z",
        base,
        target,
        "--",
    ];
    args.extend(IMAGE_INPUTS);
    let mut paths: Vec<_> = String::from_utf8(git(repo, &args)?)?
        .split_terminator('\0')
        .map(str::to_owned)
        .collect();
    let settings = |commit: &str, path: &str| -> Option<Vec<String>> {
        let text = git(repo, &["show", &format!("{commit}:{path}")]).ok()?;
        Some(
            String::from_utf8(text)
                .ok()?
                .lines()
                .map(|line| line.trim().to_owned())
                .filter(|line| !line.is_empty() && !line.starts_with('#'))
                .collect(),
        )
    };
    // Cargo reads neither a dependency's own lock file nor its empty [workspace] table,
    // which only serves builds of the library by itself.
    let library = |commit: &str, path: &str| {
        settings(commit, path).map(|mut lines| {
            lines.retain(|line| line != "[workspace]");
            lines
        })
    };
    paths.retain(|path| {
        let file = path.rsplit('/').next();
        !path.starts_with("libs/")
            || file != Some("Cargo.lock")
                && (file != Some("Cargo.toml") || library(base, path) != library(target, path))
    });
    // The root manifest changes with each test added. These sections reach the boot
    // image without a change under kernel/.
    let sections = ["[profile", "[patch", "[features", "[build-dependencies"];
    let boot_sections = |commit: &str| {
        settings(commit, "Cargo.toml").map(|mut lines| {
            let mut wanted = false;
            lines.retain(|line| {
                if line.starts_with('[') {
                    wanted = sections.iter().any(|section| line.starts_with(section));
                }
                wanted
            });
            lines
        })
    };
    if boot_sections(base) != boot_sections(target) {
        paths.push("Cargo.toml".into());
    }
    // Where one of the two has these libraries itself, its links differ above.
    if let (Some(from), Some(to)) = (pinned(repo, base), breengel.map(str::to_owned).or_else(|| pinned(repo, target))) {
        if from != to {
            paths.extend(image_drawing_changes(repo, &from, &to));
        }
    }
    Ok(paths)
}

/// A time as 20261229T071903Z.
pub(super) fn utc(seconds: u64) -> String {
    let (mut days, time) = (seconds / 86400, seconds % 86400);
    let mut year = 1970;
    let leap = |year: u64| year % 4 == 0 && year % 100 != 0 || year % 400 == 0;
    while days >= 365 + u64::from(leap(year)) {
        days -= 365 + u64::from(leap(year));
        year += 1;
    }
    let mut month = 0;
    let february = 28 + u64::from(leap(year));
    let lengths = [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    while days >= lengths[month] {
        days -= lengths[month];
        month += 1;
    }
    let (hour, minute, second) = (time / 3600, time / 60 % 60, time % 60);
    let (month, day) = (month + 1, days + 1);
    format!("{year}{month:02}{day:02}T{hour:02}{minute:02}{second:02}Z")
}

/// What the syncs have put on the box, and whether a whole one did. The last sync that names a
/// path decides, so an earlier one has no say about a path that was retired or replaced since.
fn recorded(record: &Record) -> BTreeMap<&str, (&Entry, bool)> {
    let mut found = BTreeMap::new();
    for sync in &record.syncs {
        for change in &sync.changes {
            match &change.new {
                Some(new) => found.insert(change.path.as_str(), (new, sync.only.is_empty())),
                None => found.remove(change.path.as_str()),
            };
        }
    }
    found
}

/// The entries of `live` that a recorded sync put there.
pub(super) fn placed(record: &Record, live: &Tree) -> Tree {
    let recorded = recorded(record).into_iter();
    recorded
        .filter(|(path, (entry, _))| live.get(*path) == Some(*entry))
        .map(|(path, (entry, _))| (path.to_owned(), entry.clone()))
        .collect()
}

/// The files and links that whole syncs put on the box where `wanted` has nothing, as they
/// recorded them. A sync of named programs can be of a Wonderland or a Gus Kit that no
/// commit of Breenix knows, so what only such a sync put there does not count. The shared
/// library and the data that programs read stay too: programs of the box's own can need them.
fn retired(record: &Record, wanted: &Tree) -> Tree {
    recorded(record)
        .into_iter()
        .filter(|(_, (entry, whole))| {
            *whole && matches!(entry.node, Node::File { .. } | Node::Link { .. })
        })
        .filter(|(path, _)| {
            !wanted.contains_key(*path) && !is_data(path) && !LIBRARIES.contains(path)
        })
        .map(|(path, (entry, _))| (path.to_owned(), entry.clone()))
        .collect()
}

/// Every link on the way from `path` to what it leads to in the end, and then that. `links`
/// has the text of each link on the box.
pub(super) fn way(links: &BTreeMap<String, String>, path: &str) -> Vec<String> {
    let mut seen = Vec::new();
    let mut at = String::new();
    let mut parts: Vec<_> = path.split('/').rev().collect();
    while let Some(part) = parts.pop() {
        let above = at.rfind('/').unwrap_or(0);
        match part {
            "" | "." => continue,
            ".." => {
                at.truncate(above);
                continue;
            }
            _ => {}
        }
        let above = at.len();
        at = format!("{at}/{part}");
        let Some(target) = links.get(&at) else {
            continue;
        };
        seen.push(at.clone());
        // More links than any system follows are a loop.
        if seen.len() > 40 {
            return seen;
        }
        at.truncate(if target.starts_with('/') { 0 } else { above });
        parts.extend(target.split('/').rev());
    }
    seen.push(at);
    seen
}

/// The wanted paths that the link at `path` needs: its target and the directories above it.
fn behind(wanted: &Tree, path: &str) -> Vec<String> {
    let Some(Node::Link { target }) = wanted.get(path).map(|entry| &entry.node) else {
        return Vec::new();
    };
    let mut full = PathBuf::from(path);
    full.pop();
    for part in Path::new(target).components() {
        match part {
            Component::ParentDir => drop(full.pop()),
            part => full.push(part),
        }
    }
    full.ancestors()
        .filter_map(Path::to_str)
        .filter(|path| wanted.contains_key(*path))
        .map(str::to_owned)
        .collect()
}

/// The paths whose image file has several names, when those are separate files on the box.
/// A sync of one name splits them, and equal bytes alone do not show it.
fn split(wanted: &Tree, live: &Tree) -> BTreeSet<String> {
    let mut files: BTreeMap<&str, Vec<&String>> = BTreeMap::new();
    for (path, entry) in wanted {
        if matches!(entry.node, Node::File { .. }) {
            files.entry(&entry.inode).or_default().push(path);
        }
    }
    let inode = |path: &String| live.get(path).map(|entry| &entry.inode);
    files
        .into_values()
        .filter(|names| names.iter().any(|path| inode(path) != inode(names[0])))
        .flatten()
        .cloned()
        .collect()
}

/// The differences to install. `only` holds commands, and paths of files that are none.
/// Directories are created when missing and otherwise left alone.
/// An old copy of a moved command goes only if it is still what a recorded sync put there.
/// What is in `left` goes too: the names that the survey of a whole sync found to be left over,
/// and the manual pages of commands that are gone.
pub(super) fn select(
    wanted: &Tree,
    live: &Tree,
    left: &BTreeSet<String>,
    only: &[String],
    placed: &Tree,
) -> Result<Vec<Change>> {
    let name = |path: &str| path.rsplit('/').next().unwrap_or_default().to_owned();
    // The same names also label links in other directories, which may not exist on the box yet.
    let is = |path: &str, command: &str| {
        path == command
            || path.rsplit_once('/').is_some_and(|(parent, name)| {
                (COMMANDS.contains(&parent) || parent.starts_with(PRIVATE)) && name == command
            })
    };
    for command in only {
        if !wanted.keys().any(|path| is(path, command)) {
            return Err(format!("Breenix installs no {command:?}").into());
        }
    }
    let mut chosen = candidates(wanted);
    chosen.retain(|path| only.iter().any(|command| is(path, command)));
    // A chosen link needs what it leads to. A link to a chosen program is one more name of it,
    // whatever that name is: mkfs.ext4 of mkfs-ext4, and sh of psh.
    loop {
        let before = chosen.len();
        for path in wanted.keys() {
            let needs = behind(wanted, path);
            let program = |path: &String| {
                chosen.contains(path) && !matches!(wanted[path].node, Node::Dir { .. })
            };
            if chosen.contains(path) || needs.iter().any(program) {
                chosen.insert(path.clone());
                chosen.extend(needs);
            }
        }
        if chosen.len() == before {
            break;
        }
    }
    // A new file needs the directories above it that the box lacks.
    for path in chosen.clone() {
        let above = Path::new(&path).ancestors().skip(1);
        let above = above.filter_map(Path::to_str).map(str::to_owned);
        chosen.extend(above.filter(|path| !live.contains_key(path)));
    }
    // One new file then takes those names.
    let split = if only.is_empty() {
        split(wanted, live)
    } else {
        BTreeSet::new()
    };
    let mut changes = Vec::new();
    let mut removed: BTreeSet<_> = candidates(wanted)
        .into_iter()
        .filter(|path| !wanted.contains_key(path))
        .filter(|path| {
            live.get(path)
                .is_some_and(|entry| placed.get(path) == Some(entry))
        })
        .collect();
    // Directories stay.
    removed.extend(
        left.iter()
            .filter(|path| !wanted.contains_key(*path))
            .cloned(),
    );
    let moved = removed.into_iter().map(|path| (path, None));
    let installed = wanted
        .iter()
        .map(|(path, entry)| (path.clone(), Some(entry)));
    for (path, new) in installed.chain(moved) {
        let old = live.get(&path);
        let nodes = (old.map(|entry| &entry.node), new.map(|entry| &entry.node));
        let same = nodes.0 == nodes.1 && !split.contains(&path);
        if same || !only.is_empty() && !chosen.contains(&path) && !left.contains(&path) {
            continue;
        }
        match nodes {
            (Some(Node::Dir { .. }), Some(Node::Dir { .. })) => continue,
            (Some(Node::Dir { .. } | Node::Other), None) => continue,
            (Some(Node::Dir { .. } | Node::Other), Some(_)) | (Some(_), Some(Node::Dir { .. })) => {
                return Err(format!("{path} on the box has another file type").into());
            }
            _ => {}
        }
        changes.push(Change {
            name: name(&path),
            path,
            old: old.cloned(),
            new: new.cloned(),
        });
    }
    Ok(changes)
}

/// The paths to look at on the box: the wanted ones and their names in each command directory.
pub(super) fn candidates(wanted: &Tree) -> BTreeSet<String> {
    let mut paths: BTreeSet<_> = wanted.keys().cloned().collect();
    for path in wanted.keys() {
        if let Some((parent, name)) = path.rsplit_once('/') {
            if COMMANDS.contains(&parent) {
                paths.extend(COMMANDS.map(|directory| format!("{directory}/{name}")));
            }
        }
    }
    paths
}

fn inode(entry: &Option<Entry>) -> String {
    quote(entry.as_ref().map_or("", |entry| &entry.inode))
}

fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

const FUNCTIONS: &str = r#"
fail() { printf 'bdev: %s\n' "$*" >&2; exit 1; }
look() {
    if [ -L "$1" ]; then
        kind=link
        detail=$(stat -c '%d:%i' "$1")
        detail="$detail $(readlink "$1")"
    elif [ -d "$1" ]; then
        kind=dir
        detail=$(stat -c '%d:%i %a %u %g' "$1")
    elif [ -f "$1" ]; then
        kind=file
        detail=$(stat -c '%d:%i %a %u %g %s' "$1")
        detail="$detail $(sha256sum < "$1")"
        detail=${detail%  -}
    elif [ -e "$1" ]; then
        kind=other
        detail=$(stat -c '%d:%i -' "$1")
    else
        return 0
    fi
    printf '%s\t%s\t%s\n' "$kind" "$1" "$detail"
}
# A rename replaces a file whole only within one mount. Device numbers do not settle that:
# two mounts can show one file system. So link a file of the stage into the directory. The
# directory can be the stage's own parent, where the stage has its name.
together() {
    probe=$2/${1##*/}-probe
    : > "$1/new-probe"
    ln -PT "$1/new-probe" "$probe" || fail "$2 cannot take files from $1"
    rm -f "$probe"
}
identity() { stat -c '%d:%i' "$1" 2> /dev/null || :; }
changed() { fail "changed on the box during the sync: $1"; }
# Replace only the file whose device and inode the record has for
# this path. With -T, the last name is taken as it is, even if it leads to a directory.
expect() { [ "$(identity "$1")" = "$2" ] || changed "$1"; }
place() {
    expect "$2" "$3"
    # ln refuses a name that is taken. A directory replaces only an empty one.
    if [ -z "$3" ] && { [ -L "$1" ] || [ ! -d "$1" ]; }; then
        ln -PT "$1" "$2"
        rm -f "$1"
    elif [ -L "$1" ] && [ "$1" -ef "$2" ]; then
        # From the stage the link leads to the file it replaces: mv says that they are one.
        mv -fT "$2" "$1-old"
        ln -PT "$1" "$2"
        rm -f "$1" "$1-old"
    else
        mv -fT "$1" "$2"
    fi
}
# The folder for what goes from the folder $1: $2 if it is on the same mount, and else one at the
# top of that mount. It must be root's alone. It fails if either is behind a link.
shelter() (
    cd -P "$1" 2> /dev/null && [ "$(pwd -P)" = "$1" ] || exit 1
    top=$(stat -c %m .) && mkdir -p "${2%/*}" || exit 1
    there=$2
    [ -d "$2" ] || there=${2%/*}
    if [ "$(stat -c %m "$there/.")" = "$top" ]; then there=$2; else there=${top%/}/.breenix-retired; fi
    mkdir -m 700 "$there" 2> /dev/null || :
    cd -P "$there" 2> /dev/null && [ "$(pwd -P)" = "$there" ] || exit 1
    [ "$(stat -c '%u %a' .)" = "$(id -u) 700" ] || exit 1
    printf '%s\n' "$there"
)
stays() { printf 'stays\t%s\t%s\n' "$1" "$2"; }
made=
# Move $1, whose device and inode are $2, to its path $5 in the folder $4 of its shelter, which $3
# helps to find. It is one rename, which takes the file whole, with whatever was written to it. If
# that fails, the file stays. The shell stays in the folder that it entered, so a link that takes
# the folder's place is not followed. If it moved another file than the recorded one, that goes back.
retire() {
    from=${1%/*}
    there=$(shelter "$from" "$3") || { stays "$1" 'because its folder or the one for retired files changed'; return; }
    there=$there/$4
    case $made in
    *" $there "*) ;;
    *)
        said=$(mkdir -m 700 "$there" 2>&1) || { stays "$1" "$(echo $said)"; return; }
        made="$made $there "
        ;;
    esac
    to=$there$5
    said=$(mkdir -p "${to%/*}" 2>&1) || { stays "$1" "$(echo $said)"; return; }
    cd -P "$from" && [ "$(pwd -P)" = "$from" ] || changed "$1"
    name=./${1##*/}
    [ "$(identity "$name")" = "$2" ] || changed "$1"
    said=$(mv -nT --no-copy "$name" "$to" 2>&1) || :
    case $(identity "$to") in
    "$2") printf 'moved\t%s\n' "$there" ;;
    '') stays "$1" "$(echo $said)" ;;
    *)
        mv -nT --no-copy "$to" "$name" || :
        [ -z "$(identity "$to")" ] || fail "$1 is now at $to"
        changed "$1"
        ;;
    esac
}
# How many folders are in the folder $1 of retired files, and how many KB they hold.
count() {
    [ -d "$1" ] && [ ! -L "$1" ] || return 0
    [ "$(stat -c '%u %a' "$1")" = "$(id -u) 700" ] || return 0
    size=$(du -sk "$1") && printf '%s\t%s\t%s\n' "$(ls -A "$1" | wc -l | tr -d ' ')" "${size%%[!0-9]*}" "$1" || :
}
# Remove a sync's directory.
clear() {
    set +f
    rm -rf "$1"/new-*
    set -f
    rmdir "$1" || :
}
"#;

/// Root's view of the box. Tests give it a directory instead of / and their own tools.
pub(super) struct Live<'a> {
    pub remote: &'a BoxPaths<'a>,
    pub root: &'a str,
    pub tools: &'a str,
    /// Whether the image's commit is its disk's, as the development VM's record has it. On
    /// another box it is the running kernel's, which can be newer than the programs.
    pub vm: bool,
    /// Whether the box is a cloud machine. A new image replaces its whole disk, and a new
    /// kernel alone replaces nothing here, so the record that is there is this system's.
    pub cloud: bool,
}

impl Live<'_> {
    fn at(&self, path: &str) -> String {
        format!("{}{path}", self.root)
    }

    fn state(&self, name: &str) -> String {
        self.at(&format!("{STATE}/{name}"))
    }

    /// Run a script as root. It arrives on stdin as one function, so a connection
    /// lost on the way does not run a part of it.
    fn script(&self, body: &str) -> Result<Vec<u8>> {
        let mut child = self
            .remote
            .ssh(&["/usr/bin/sudo", "-n", "/bin/sh", "-s"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let script = format!(
            "set -efu\numask 022\nLC_ALL=C PATH={}\nexport LC_ALL PATH\n{FUNCTIONS}\nrun() {{\n:\n{body}\n}}\nrun < /dev/null\n",
            self.tools
        );
        let mut stdin = child.stdin.take().unwrap();
        // The script produces output only after the function has arrived in full.
        let written = stdin.write_all(&name_bytes(&script));
        drop(stdin);
        let output = checked(child.wait_with_output()?, "script on the box")?;
        written?;
        Ok(output)
    }

    /// Send the new files' bytes to the sync's directory in one stream, a compressed tar.
    /// Links and directories are made there instead. The caller checks what arrived.
    /// The box's tar can be an older one than this commit's, and as root each restores owners
    /// unasked, so it gets no option for that: the first ones refuse --same-owner.
    fn send(&self, sync: &Sync, files: &Path, sent: &[(usize, &Node)]) -> Result<()> {
        let directory = self.at(&sync.directory());
        let mut gzip = Command::new("/usr/bin/gzip")
            .arg("-3")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut archive = gzip.stdin.take().expect("piped");
        let extract = self
            .remote
            .ssh(&[
                "/usr/bin/sudo",
                "-n",
                "/bin/tar",
                "-xzpf",
                "-",
                "-C",
                &directory,
                "--numeric-owner",
            ])
            .stdin(gzip.stdout.take().expect("piped"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let written = (|| -> Result<()> {
            for (index, node) in sent {
                let bytes = fs::read(files.join(&sync.changes[*index].path[1..]))?;
                let name = format!("new-{index}");
                archive.write_all(&tar_header(&name, node, sync.time_unix_ms / 1000)?)?;
                archive.write_all(&bytes)?;
                archive.write_all(&vec![0; bytes.len().next_multiple_of(512) - bytes.len()])?;
            }
            Ok(archive.write_all(&[0; 1024])?)
        })();
        drop(archive);
        let output = extract.wait_with_output()?;
        let packed = gzip.wait()?;
        // The box's own error says more than the broken pipe it leaves here.
        checked(output, "send the new files")?;
        written?;
        if !packed.success() {
            return Err(format!("gzip failed ({packed})").into());
        }
        Ok(())
    }

    /// Publish a record. bput stages it beside its name and renames it into place.
    fn put_record(&self, name: &str, record: &Record) -> Result<()> {
        let bytes = format!("{:#}\n", record.to_json()).into_bytes();
        let mut file = tempfile::tempfile()?;
        file.write_all(&bytes)?;
        io::Seek::rewind(&mut file)?;
        let path = self.state(name);
        let size = bytes.len().to_string();
        let digest = format!("{:x}", Sha256::digest(&bytes));
        let upload = ["/usr/bin/sudo", "-n", "/bin/bput", &path, &size, &digest];
        let output = self
            .remote
            .ssh(&[&upload[..], &["644"]].concat())
            .stdin(file)
            .output()?;
        checked(output, &format!("upload {path}")).map(drop)
    }

    /// The SHA-256 of each file that no build makes, by its path, and what names the box's toolchain,
    /// or its processor when it has none.
    pub fn data(&self) -> Result<(BTreeMap<String, String>, String)> {
        let said = String::from_utf8(self.script(&format!(
            "set +f\nfor file in {} {} {}/*.ttf; do\n\
             if [ -f \"$file\" ]; then sha256sum \"$file\"; fi\n\
             done\nset -f\nfor folder in {licenses} {manuals}; do\n\
             if [ -d \"$folder\" ]; then find \"$folder\" -type f -exec sha256sum {{}} +; fi\ndone\n\
             echo\nif [ -e {current} ]; then cat {current}; else uname -m; fi\n",
            quote(&self.at(ORDERS)),
            quote(&self.at(CERTIFICATES)),
            quote(&self.at(FONTS)),
            current = quote(&self.at(&format!("{TOOLCHAIN}/CURRENT"))),
            licenses = quote(&self.at(LICENSES)),
            manuals = quote(&self.at(MANUALS))
        ))?)?;
        let (files, current) = said.split_once("\n\n").unwrap_or(("", said.trim_start()));
        let digest = |line: &str| {
            let (digest, path) = line.split_once("  ")?;
            Some((path.strip_prefix(self.root)?.to_owned(), digest.to_owned()))
        };
        Ok((files.lines().filter_map(digest).collect(), current.to_owned()))
    }

    /// Bring the defaults that wait on the box into /etc, and record the commit that they are of only when that has
    /// ended well. A sync of the whole of commit `whole` always looks. What it says is as from `reconcile_etc`, and
    /// also None if nothing waited. `pending` is as `record` says it.
    pub fn settle_etc(&self, record: &mut Record, pending: bool, whole: Option<&str>) -> Result<Option<Vec<String>>> {
        let Some(commit) = whole.map(str::to_owned).or_else(|| record.outstanding.clone()) else {
            return Ok(None);
        };
        let before = (record.factory.clone(), record.outstanding.clone());
        let own = self.reconcile_etc();
        if own.is_some() {
            record.factory = Some(commit);
            record.outstanding = None;
        } else {
            record.outstanding = Some(commit);
        }
        if before != (record.factory.clone(), record.outstanding.clone()) {
            self.put_record(if pending { PENDING } else { RECORD }, record)?;
        }
        Ok(own)
    }

    /// Bring the new defaults into /etc now, by the rules of the box's next start, and name the files
    /// there that are not the defaults: the ones that somebody changed or removed, those that the
    /// rules call the machine's own, and those that the defaults no longer have. Accounts are always the
    /// machine's own. None leaves /etc to the next start, and so does a trial of a kernel.
    pub fn reconcile_etc(&self) -> Option<Vec<String>> {
        let said = self.script(&format!(
            "said=$({} 2>&1) || fail \"$said\"\nprintf '%s\\n' \"$said\"\n\
             cd {}\nfind . ! -type d | sort | while IFS= read -r name; do\nname=${{name#./}}\n\
             if [ -L \"$name\" ]; then [ \"$(readlink \"$name\")\" = \"$(readlink {etc}/\"$name\")\" ]\n\
             else cmp -s \"$name\" {etc}/\"$name\"; fi || printf 'own\\t%s\\n' \"$name\"\ndone\n\
             if [ -f {etc}/.breenix-factory ]; then\nwhile IFS=$(printf '\\t') read -r hash name; do\n\
             if [ -z \"$name\" ] || [ -e \"$name\" ] || [ -L \"$name\" ]; then continue; fi\n\
             if [ -e {etc}/\"$name\" ] || [ -L {etc}/\"$name\" ]; then printf 'own\\t%s\\n' \"$name\"; fi\n\
             done < {etc}/.breenix-factory\nfi\n",
            quote(&self.at(ETC_RECONCILE)),
            quote(&self.at(FACTORY)),
            etc = quote(&self.at("/etc"))
        ));
        match said {
            Ok(said) => {
                let (mut own, mut staged) = (Vec::new(), false);
                for line in lines(&said).filter(|line| !line.is_empty()) {
                    if let Some(name) = line.strip_prefix("own\t") {
                        own.extend((!ACCOUNTS.contains(&name)).then(|| name.to_owned()));
                    } else {
                        staged |= line.contains(" trial: ");
                        eprintln!("{line}");
                    }
                }
                own.sort();
                (!staged).then_some(own)
            }
            Err(error) => {
                eprintln!("bdev: warning: the new files are not in /etc yet: {error}");
                None
            }
        }
    }

    /// The toolchain that the box compiles with, and the SHA-256 of the C library in it.
    pub fn toolchain(&self) -> Result<Option<(String, String)>> {
        let place = quote(&self.at(TOOLCHAIN));
        let said = String::from_utf8(self.script(&format!(
            "if [ -e {place}/CURRENT ]; then\nid=$(cat {place}/CURRENT)\nprintf '%s\\n' \"$id\"\n\
             cat {place}/\"$id\"/MANIFEST.json\nfi\n"
        ))?)?;
        let Some((id, manifest)) = said.split_once('\n') else {
            return Ok(None);
        };
        let manifest: Value = libjson::from_str(manifest)?;
        let digest = manifest["files"]["lib/libc.a"]["sha256"].as_str();
        Ok(Some((id.to_owned(), digest.unwrap_or_default().to_owned())))
    }

    /// The running programs that hold a file which the box has replaced or removed, as the
    /// executable mappings of each process name it: the program itself, or a library.
    pub fn outdated(&self) -> Result<Vec<Outdated>> {
        let processes = quote(&self.at("/proc"));
        // A process can end during the reading.
        let listing = self.script(&format!(
            "set +f\ngrep -H '^[^ ]* ..x. .* (deleted)$' {processes}/[0-9]*/maps 2> /dev/null || :\n\
             grep -H '' {processes}/[0-9]*/comm 2> /dev/null || :\nset -f\n"
        ))?;
        let (mut files, mut names) = (BTreeSet::new(), BTreeMap::new());
        for line in lines(&listing) {
            let row = line
                .strip_prefix(&self.at("/proc/"))
                .and_then(|row| row.split_once('/'));
            let Some((pid, row)) = row else {
                return Err(format!("unexpected process line {line:?}").into());
            };
            let pid: u32 = pid.parse()?;
            if let Some(name) = row.strip_prefix("comm:") {
                names.insert(pid, name.to_owned());
            } else if let Some((_, file)) = row.split_once(" /") {
                let file = file.strip_suffix(" (deleted)").unwrap_or(file);
                files.insert((pid, format!("/{file}")));
            }
        }
        let mut found: Vec<Outdated> = Vec::new();
        for (pid, file) in files {
            match found.last_mut().filter(|last| last.pid == pid) {
                Some(last) => last.files.push(file),
                None => found.push(Outdated {
                    pid,
                    name: names.get(&pid).cloned().unwrap_or_default(),
                    files: vec![file],
                }),
            }
        }
        Ok(found)
    }

    /// What is at each of `paths`. One process reads many files, because a process for each
    /// took longer than the reading.
    pub fn inventory<'p>(&self, paths: impl IntoIterator<Item = &'p String>) -> Result<Tree> {
        let paths: Vec<_> = paths.into_iter().map(|path| self.at(path)).collect();
        let on_each = |command: &str, paths: &[&str]| -> String {
            let lines = paths.chunks(200).map(|paths| {
                let names: String = paths
                    .iter()
                    .map(|path| format!(" {}", quote(path)))
                    .collect();
                command.replace("{}", &names)
            });
            lines.collect()
        };
        // stat says nothing on stdout about a path with nothing there.
        let all: Vec<_> = paths.iter().map(String::as_str).collect();
        let listing = self.script(&on_each(
            "stat -c '%f %d:%i %a %u %g %s %n'{} 2> /dev/null || :\n",
            &all,
        ))?;
        let mut tree = Tree::new();
        let mut files = Vec::new();
        let mut links = Vec::new();
        for line in lines(&listing) {
            let fields: Vec<_> = line.splitn(7, ' ').collect();
            let [kind, inode, mode, uid, gid, size, path] = fields[..] else {
                return Err(format!("unexpected stat line {line:?}").into());
            };
            let (uid, gid, mode) = (uid.parse()?, gid.parse()?, mode.to_owned());
            let node = match u32::from_str_radix(kind, 16)? >> 12 {
                0o04 => Node::Dir { mode, uid, gid },
                0o10 => {
                    files.push(path.to_owned());
                    Node::File {
                        sha256: String::new(),
                        size: size.parse()?,
                        mode,
                        uid,
                        gid,
                    }
                }
                0o12 => {
                    links.push(path.to_owned());
                    Node::Link {
                        target: String::new(),
                    }
                }
                _ => Node::Other,
            };
            let path = path
                .strip_prefix(self.root)
                .ok_or("listing left the root")?;
            let inode = inode.into();
            tree.insert(path.into(), Entry { inode, node });
        }
        // Each sha256sum has few enough names that a pipe keeps its lines whole.
        let names: Vec<_> = files.iter().map(String::as_str).collect();
        let hashes = self.script(&format!(
            "{{ :\n{}}} | xargs -0 -r -n 16 -P 4 sha256sum\n",
            on_each("printf '%s\\0'{}\n", &names)
        ))?;
        let digests: Vec<_> = lines(&hashes)
            .filter_map(|line| {
                line.split_once("  ")
                    .map(|(digest, path)| (path.to_owned(), digest.to_owned()))
            })
            .collect();
        let names: Vec<_> = links.iter().map(String::as_str).collect();
        let targets = self.script(&on_each("readlink{}\n", &names))?;
        let targets: Vec<_> = lines(&targets).collect();
        if digests.len() != files.len() {
            return Err("the box did not hash each file".into());
        }
        if targets.len() != links.len() {
            return Err("the box did not name the target of each link".into());
        }
        for (path, found) in digests.into_iter().chain(links.into_iter().zip(targets)) {
            match tree
                .get_mut(&path[self.root.len()..])
                .map(|entry| &mut entry.node)
            {
                Some(Node::File { sha256, .. }) => *sha256 = found,
                Some(Node::Link { target }) => *target = found,
                _ => return Err(format!("unexpected path {path:?}").into()),
            }
        }
        Ok(tree)
    }

    /// What a sync compares: the candidates, and for a whole sync an old image's BusyBox
    /// names: /bin/busybox, each name in its corpus directory, and each name in the corpus
    /// or a command directory that leads to BusyBox's file, itself or through symbolic
    /// links. Only those are read, so the survey hashes no other command. A whole sync also
    /// looks at what earlier ones put where `wanted` has nothing. The second result is what
    /// it retires: the BusyBox names, and each of those paths that still has the recorded
    /// file, by its inode, bytes, mode, and owner. Any other file there is not the sync's.
    pub fn survey(
        &self,
        wanted: &Tree,
        only: &[String],
        record: &Record,
    ) -> Result<(Tree, BTreeSet<String>)> {
        let mut paths = candidates(wanted);
        if !only.is_empty() {
            return Ok((self.inventory(&paths)?, BTreeSet::new()));
        }
        let retired = retired(record, wanted);
        paths.extend(retired.keys().cloned());
        let mut tree = self.inventory(&paths)?;
        let ours = retired.into_iter();
        let ours = ours.filter(|(path, entry)| tree.get(path) == Some(entry));
        let ours: Vec<_> = ours.map(|(path, _)| path).collect();
        let busybox = quote(&self.at(OLD_BUSYBOX));
        let corpus = quote(&self.at(OLD_CORPUS));
        // The three patterns cover hidden names too. An unmatched pattern stays as it is
        // and names no file, which the loops skip.
        let names = |directories: &[&str]| -> String {
            directories
                .iter()
                .flat_map(|directory| {
                    let directory = quote(&self.at(directory));
                    ["*", ".[!.]*", "..?*"].map(|pattern| format!(" {directory}/{pattern}"))
                })
                .collect()
        };
        let in_corpus = names(&[OLD_CORPUS]);
        let everywhere = names(&[&[OLD_CORPUS][..], &COMMANDS].concat());
        // The script runs with globbing off. BusyBox is the file at either of its own
        // names, and a name is BusyBox's when the file it leads to has the same device
        // and inode.
        let (found, mut left) = self.lines(&format!(
            "look {busybox}\nset +f\nfor name in{in_corpus}; do look \"$name\"; done\n\
             if [ -L {busybox} ] || [ -f {busybox} ]; then printf 'busybox\\t%s\\n' {busybox}; fi\n\
             boxes=\nfor name in {busybox} {corpus}/busybox; do\n\
             if [ -f \"$name\" ] && [ ! -L \"$name\" ]; then boxes=\"$boxes $(identity \"$name\")\"; fi\n\
             done\n\
             if [ -n \"$boxes\" ]; then\n\
             for name in{everywhere}; do\n\
             [ -f \"$name\" ] || continue\n\
             id=$(stat -L -c '%d:%i' \"$name\" 2> /dev/null) || continue\n\
             case \" $boxes \" in *\" $id \"*) look \"$name\"; printf 'busybox\\t%s\\n' \"$name\" ;; esac\n\
             done\nfi\nset -f\n"
        ))?;
        tree.extend(found);
        left.extend(ours);
        Ok((tree, left))
    }

    /// What the box has at the manual pages that syncs put there and that are not among the `pages` of a
    /// checkout: those of commands that are gone. The second result is what a sync retires, those that are
    /// still as recorded. A checkout from before the syncs brought pages says nothing.
    pub fn pages_gone(&self, record: &Record, pages: &BTreeSet<String>) -> Result<(Tree, BTreeSet<String>)> {
        let mut ours = recorded(record);
        ours.retain(|path, _| is_page(path) && !pages.is_empty() && !pages.contains(*path));
        if ours.is_empty() {
            return Ok((Tree::new(), BTreeSet::new()));
        }
        let paths: Vec<_> = ours.keys().map(|path| path.to_string()).collect();
        let found = self.inventory(&paths)?;
        let same = found.iter().filter(|(path, entry)| ours[path.as_str()].0 == *entry);
        let same = same.map(|(path, _)| path.clone()).collect();
        Ok((found, same))
    }

    /// Take from `changes` each path to retire that the box still uses, or that cannot be moved, and
    /// say why it stays. In use is what a link that stays leads to, over any number of links, with
    /// all that is in a folder at the end, and what a file in /etc or a crontab names by its whole
    /// path, such as a login shell or a service's program. A path that is only the beginning of
    /// such a name stays too.
    pub fn keep(&self, changes: &mut Vec<Change>) -> Result<BTreeMap<String, String>> {
        let gone = changes.iter().filter(|change| change.new.is_none());
        let gone: BTreeSet<_> = gone.map(|change| change.path.clone()).collect();
        let mut stays = BTreeMap::new();
        if gone.is_empty() {
            return Ok(stays);
        }
        let shelter = quote(&self.at(RETIRED));
        let tops = self.tops();
        let names: String = gone.iter().map(|path| format!(" {}", quote(path))).collect();
        let above = |path: &String| path.rsplit_once('/').map(|(above, _)| above.to_owned());
        let folders: BTreeSet<_> = gone.iter().filter_map(above).collect();
        let look: String = folders
            .iter()
            .map(|parent| {
                let there = quote(&self.at(parent));
                format!(
                    "shelter {there} {shelter} > /dev/null || printf 'fixed\\t%s\\n' {}\n",
                    quote(parent)
                )
            })
            .collect();
        // grep says 1 when it finds nothing. With any other trouble, everything stays.
        let found = self.script(&format!(
            "{look}for place in {} {}; do\n[ -d \"$place\" ] || continue\n\
             printf '%s\\n'{names} | grep -rhoaF -f - \"$place\" || [ $? = 1 ] || echo unread\ndone\n",
            quote(&self.at("/etc")),
            quote(&self.at("/var/spool/cron"))
        ))?;
        let found: BTreeSet<_> = lines(&found).collect();
        for path in &gone {
            let parent = above(path).unwrap_or_default();
            let why = if found.contains("unread") {
                "because /etc cannot be read whole"
            } else if found.contains(&format!("fixed\t{parent}")) {
                "because its folder, or the one for retired files on its mount, is behind a link, or the \
                 latter is not root's with mode 700"
            } else if found.contains(path) {
                "which a file in /etc or a crontab names"
            } else {
                continue;
            };
            stays.insert(path.clone(), why.to_owned());
        }
        // A folder can go during the reading. find stays on one device. Homes are often on another,
        // and only their folders of programs are read.
        let top = quote(if self.root.is_empty() { "/" } else { self.root });
        let found = self.script(&format!(
            "links() {{ find \"$1\" -xdev -type l 2> /dev/null || [ $? = 1 ]; }}\nlinks {top}\n\
             main=$(stat -c %d {top})\nfor place in{tops}; do\n\
             [ -d \"$place\" ] && [ ! -L \"$place\" ] && [ \"$(stat -c %d \"$place\")\" != \"$main\" ] || continue\n\
             links \"$place\"\ndone\n\
             if [ -f {passwd} ]; then\nwhile IFS=: read -r _ _ _ _ _ home _ || [ -n \"$home\" ]; do\n\
             for place in {home}\"$home/bin\" {home}\"$home/.local/bin\"; do\n\
             place=$(cd -P \"$place\" 2> /dev/null && pwd -P) || continue\n\
             find \"$place\" -maxdepth 1 -type l 2> /dev/null || [ $? = 1 ]\n\
             done\ndone < {passwd}\nfi\n",
            passwd = quote(&self.at("/etc/passwd")),
            home = quote(self.root)
        ))?;
        let paths = lines(&found).filter_map(|path| Some(path.strip_prefix(self.root)?.to_owned()));
        let paths: Vec<_> = paths.collect();
        let mut links = BTreeMap::new();
        for (path, entry) in self.inventory(&paths)? {
            if let Node::Link { target } = entry.node {
                links.insert(path, target);
            }
        }
        for change in changes.iter() {
            match change.new.as_ref().map(|new| &new.node) {
                Some(Node::Link { target }) => links.insert(change.path.clone(), target.clone()),
                Some(_) => links.remove(&change.path),
                None => None,
            };
        }
        // What was retired before needs nothing more.
        let before = |path: &str| path.starts_with(RETIRED) || path.contains(&format!("{TOP_RETIRED}/"));
        let starts = links.keys().filter(|path| !gone.contains(*path) && !before(path));
        let mut starts: Vec<_> = starts.chain(stays.keys()).cloned().collect();
        while let Some(start) = starts.pop() {
            let way = way(&links, &start);
            // A link to a folder needs what is in it. One to / tells nothing.
            let folder = way.last().filter(|end| !end.is_empty());
            let folder = folder.map(|end| format!("{end}/"));
            let needs = |path: &str| {
                way.iter().any(|on| on == path)
                    || folder.as_ref().is_some_and(|folder| path.starts_with(folder))
            };
            for path in gone.iter().filter(|path| needs(path)) {
                if !stays.contains_key(path) {
                    stays.insert(path.clone(), format!("which {start} leads to"));
                    starts.push(path.clone());
                }
            }
        }
        changes.retain(|change| change.new.is_some() || !stays.contains_key(&change.path));
        Ok(stays)
    }

    /// SYSTEM_FOLDERS as words of a script.
    fn tops(&self) -> String {
        SYSTEM_FOLDERS.iter().map(|top| format!(" {}", quote(&self.at(top)))).collect()
    }

    /// If there are more than a few folders of retired files, says where they are, how much they
    /// hold, and what removes them.
    pub fn many_retired(&self) -> Result<Option<String>> {
        let said = self.script(&format!(
            "seen=\nfor place in {}{}; do\n\
             if [ -d \"$place\" ]; then place=$(stat -c %m \"$place/.\"); place=${{place%/}}{TOP_RETIRED}\n\
             else continue; fi\n\
             case $seen in *\" $place \"*) continue ;; esac\nseen=\"$seen $place \"\n\
             count \"$place\"\ndone\ncount {}\n",
            quote(if self.root.is_empty() { "/" } else { self.root }),
            self.tops(),
            quote(&self.at(RETIRED))
        ))?;
        let (mut folders, mut size, mut places) = (0, 0, Vec::new());
        for line in lines(&said) {
            let fields: Vec<_> = line.splitn(3, '\t').collect();
            let [count, kilobytes, place] = fields[..] else {
                return Err(format!("unexpected line {line:?}").into());
            };
            folders += count.parse::<usize>()?;
            size += kilobytes.parse::<u64>()?;
            places.push(place.strip_prefix(self.root).unwrap_or(place).to_owned());
        }
        Ok((folders > RETIRED_FOLDERS).then(|| {
            format!(
                "{folders} folders of retired files in {} hold {} MB. This removes them all: sudo rm -rf {}",
                places.join(" and "),
                size.div_ceil(1024),
                places.join(" ")
            )
        }))
    }

    /// The entries that `look` lines describe, and the paths that `busybox` lines name.
    fn lines(&self, body: &str) -> Result<(Tree, BTreeSet<String>)> {
        let mut tree = Tree::new();
        let mut boxes = BTreeSet::new();
        let listing = self.script(body)?;
        for line in listing
            .split(|&byte| byte == b'\n')
            .filter(|line| !line.is_empty())
        {
            if let Some(path) = line.strip_prefix(b"busybox\t") {
                let path = name_text(path);
                let path = path
                    .strip_prefix(self.root)
                    .ok_or("listing left the root")?;
                boxes.insert(path.to_owned());
                continue;
            }
            let fields: Vec<_> = line
                .splitn(3, |&byte| byte == b'\t')
                .map(name_text)
                .collect();
            let line = name_text(line);
            let [kind, path, detail] = &fields[..] else {
                return Err(format!("unexpected listing line {line:?}").into());
            };
            let (inode, detail) = detail
                .split_once(' ')
                .ok_or_else(|| format!("unexpected listing line {line:?}"))?;
            let words: Vec<_> = detail.split(' ').collect();
            let node = match (kind.as_str(), &words[..]) {
                ("link", _) => Node::Link {
                    target: detail.into(),
                },
                ("dir", [mode, uid, gid]) => Node::Dir {
                    mode: (*mode).into(),
                    uid: uid.parse()?,
                    gid: gid.parse()?,
                },
                ("file", [mode, uid, gid, size, sha256]) => Node::File {
                    sha256: (*sha256).into(),
                    size: size.parse()?,
                    mode: (*mode).into(),
                    uid: uid.parse()?,
                    gid: gid.parse()?,
                },
                ("other", _) => Node::Other,
                _ => return Err(format!("unexpected listing line {line:?}").into()),
            };
            let path = path
                .strip_prefix(self.root)
                .ok_or("listing left the root")?;
            let inode = inode.into();
            tree.insert(path.into(), Entry { inode, node });
        }
        Ok((tree, boxes))
    }

    /// The record for this image, and whether its last sync stopped before its end. The
    /// userland is then still at the commit it had before that sync.
    pub fn record(&self, image: &Image) -> Result<(Record, bool)> {
        let (pending, done) = (self.state(PENDING), self.state(RECORD));
        let bytes = self.script(&format!(
            "if [ -f {0} ]; then echo pending; cat {0}; elif [ -f {1} ]; then echo done; cat {1}; fi",
            quote(&pending),
            quote(&done)
        ))?;
        let fresh = || -> Result<Record> {
            let named = |path: &str, field: &str| -> Result<Option<String>> {
                let path = quote(&self.at(path));
                let text = self.script(&format!("if [ -f {path} ]; then cat {path}; fi"))?;
                let record: Value = libjson::from_slice(&text).unwrap_or_default();
                Ok(record[field].as_str().map(str::to_owned))
            };
            Ok(Record {
                image: image.clone(),
                commit: if self.vm {
                    Some(image.commit.clone())
                } else {
                    named(INVENTORY, "commit")?
                },
                // An image from before the commands came from Wonderland's checkout names none.
                wonderland: named(GENERATION, "wonderland")?,
                guskit: named(GENERATION, "guskit")?,
                breengel: named(GENERATION, "breengel")?,
                factory: None,
                outstanding: None,
                programs: BTreeMap::new(),
                syncs: Vec::new(),
            })
        };
        if bytes.is_empty() {
            return Ok((fresh()?, false));
        }
        let text = String::from_utf8(bytes)?;
        let (state, json) = text.split_once('\n').ok_or("invalid sync record")?;
        let mut record: Record = libjson::from_str(json)?;
        // A paired image names its own root. Its records outlast a flash of the kernel alone.
        let same = if image.root.starts_with("gen-") || self.cloud {
            record.image.root == image.root
        } else {
            record.image == *image
        };
        if !same {
            return Ok((fresh()?, false));
        }
        let pending = state == "pending";
        if let Some(sync) = record.syncs.last().filter(|_| pending) {
            record.commit = sync.previous_commit.clone();
        }
        Ok((record, pending))
    }

    /// Take from the record of the last sync, which stopped, what it did not get to. That is still as
    /// the syncs before it left it.
    pub fn reached(&self, record: &mut Record) -> Result<()> {
        if let Some(sync) = record.syncs.last_mut() {
            let live = self.inventory(sync.changes.iter().map(|change| &change.path))?;
            let done = |change: &Change| live.get(&change.path) == change.new.as_ref();
            sync.changes.retain(done);
        }
        Ok(())
    }

    /// Put each change's `new` node in place, and record what `programs` then are. `files`
    /// holds the new bytes, by path.
    /// A sync that stops partway needs no undoing: the next one installs what still differs.
    pub fn install(
        &self,
        record: Record,
        sync: Sync,
        files: &Path,
        programs: BTreeMap<String, Program>,
    ) -> Result<Record> {
        let sshd = |change: &Change| change.path == SSHD && change.new.is_some();
        if sync.changes.iter().any(sshd) {
            self.sshd_settings(&sync)?;
        }
        let certificates = |change: &Change| change.path == CERTIFICATES && change.new.is_some();
        if sync.changes.iter().any(certificates) {
            self.certificates_link()?;
        }
        let directory = quote(&self.at(&sync.directory()));
        // One command at a time uses the box, so any such directory is from a sync that stopped.
        // mkdir refuses a name that is taken, so the directory starts empty and is this sync's.
        self.script(&format!(
            "set +f\nfor old in {}*; do\n\
             if [ -d \"$old\" ] && [ ! -L \"$old\" ]; then clear \"$old\"; fi\n\
             done\nset -f\nmkdir -m 700 {directory}\n",
            quote(&self.at(STAGE))
        ))?;
        let installed = self.place(record, sync, files, programs);
        let cleared = self.script(&format!("clear {directory}\n"));
        let record = installed?;
        cleared?;
        Ok(record)
    }

    /// Give a box without settings for sshd the image's, before it gets an sshd. /etc can be
    /// another mount than the stage, and what is there belongs to the machine, so this is no
    /// change of the sync. The text is this program's own: the commit of the box can be older.
    /// The text waits in a directory that this call makes. mkdir and ln refuse a name that is
    /// taken, so nothing of the machine's is replaced or removed.
    fn sshd_settings(&self, sync: &Sync) -> Result<()> {
        let path = quote(&self.at(SSHD_CONFIG));
        let stage = self.at(&format!("/etc/ssh/.userland-sync-{}", sync.time_unix_ms));
        let (stage, new) = (quote(&stage), quote(&format!("{stage}/new-0")));
        let said = self.script(&format!(
            "if [ -e {path} ] || [ -L {path} ]; then return 0; fi\n\
             mkdir -p {}\nmkdir -m 700 {stage}\nfailed=\n\
             {{ printf '%s' {} > {new} && chmod 644 {new} && sync && ln -PT {new} {path}; }} || failed=1\n\
             clear {stage}\n\
             [ -z \"$failed\" ] || fail \"cannot add \"{path}\n\
             echo added\n",
            quote(&self.at("/etc/ssh")),
            quote(SSHD_DEFAULT)
        ))?;
        if !said.is_empty() {
            eprintln!("ADD {SSHD_CONFIG}, which keeps passwords and root out of sshd");
        }
        Ok(())
    }

    /// Give a box that has or gets the root certificates the name in /etc that programs know them
    /// by, if it has nothing there. As the settings of sshd, this is no change of the sync.
    fn certificates_link(&self) -> Result<()> {
        let path = quote(&self.at(CERTIFICATES_LINK));
        let said = self.script(&format!(
            "if [ -e {path} ] || [ -L {path} ]; then return 0; fi\n\
             (umask 022 && mkdir -p {})\nln -s {} {path}\necho added\n",
            quote(&self.at("/etc/ssl/certs")),
            quote(CERTIFICATES)
        ))?;
        if !said.is_empty() {
            eprintln!("ADD {CERTIFICATES_LINK}, a link to {CERTIFICATES}");
        }
        Ok(())
    }

    fn place(
        &self,
        mut record: Record,
        mut sync: Sync,
        files: &Path,
        programs: BTreeMap<String, Program>,
    ) -> Result<Record> {
        let created: BTreeSet<_> = sync
            .changes
            .iter()
            .filter(|change| change.old.is_none())
            .map(|change| change.path.as_str())
            .collect();
        let parents: BTreeSet<_> = sync
            .changes
            .iter()
            .filter(|change| change.new.is_some())
            .filter_map(|change| Some(change.path.rsplit_once('/')?.0))
            .filter(|parent| !created.contains(parent))
            .collect();
        let directory = quote(&self.at(&sync.directory()));
        let mut claim = format!("mkdir -p {}\n", quote(&self.at(STATE)));
        for parent in parents {
            let parent = quote(&self.at(parent));
            claim.push_str(&format!("together {directory} {parent}\n"));
        }
        self.script(&claim)?;

        let mut first: BTreeMap<&str, String> = BTreeMap::new();
        let mut sent = Vec::new();
        let mut prepare = String::new();
        let mut commit = String::new();
        for (index, change) in sync.changes.iter().enumerate() {
            let path = quote(&self.at(&change.path));
            let Some(new) = &change.new else {
                commit.push_str(&format!(
                    "retire {path} {} {} {} {}\n",
                    inode(&change.old),
                    quote(&self.at(RETIRED)),
                    quote(&sync.retired_name()),
                    quote(&change.path)
                ));
                continue;
            };
            let stage = quote(&self.at(&sync.new_file(index)));
            if let Some(source) = first.get(new.inode.as_str()) {
                // Applets are one file under many names in the image too.
                prepare.push_str(&format!("ln -PT {source} {stage}\n"));
            } else {
                match &new.node {
                    Node::File { .. } => sent.push((index, &new.node)),
                    Node::Link { target } => {
                        prepare.push_str(&format!("ln -s {} {stage}\n", quote(target)));
                    }
                    Node::Dir { mode, uid, gid } => {
                        prepare.push_str(&make_directory(&stage, mode, *uid, *gid))
                    }
                    Node::Other => return Err("unsupported file type".into()),
                }
                first.insert(&new.inode, stage.clone());
            }
            commit.push_str(&format!("place {stage} {path} {}\n", inode(&change.old)));
        }
        if !sent.is_empty() {
            self.send(&sync, files, &sent)?;
        }
        // The bytes reach the disk before any name leads to them.
        self.script(&(prepare + "sync\n"))?;

        let names: Vec<_> = (0..sync.changes.len())
            .map(|index| sync.new_file(index))
            .collect();
        let mut staged = self.inventory(&names)?;
        for (change, name) in sync.changes.iter_mut().zip(&names) {
            let new = staged.remove(name);
            if new.as_ref().map(|entry| &entry.node) != change.new.as_ref().map(|new| &new.node) {
                return Err(format!("{} did not arrive as it was sent", change.path).into());
            }
            change.new = new;
        }
        // The pending record names the very files that the next script puts in place, so
        // a later sync knows them as its own even if this one stops.
        record.syncs.push(sync.clone());
        self.put_record(PENDING, &record)?;
        let said = self.script(&commit)?;
        let said: Vec<_> = lines(&said).collect();
        let mut moved: BTreeMap<&str, usize> = BTreeMap::new();
        let mut stay = BTreeSet::new();
        for line in &said {
            let fields: Vec<_> = line.splitn(3, '\t').collect();
            match fields[..] {
                ["moved", folder] => *moved.entry(folder).or_default() += 1,
                ["stays", path, why] => {
                    let path = path.strip_prefix(self.root).unwrap_or(path);
                    eprintln!("KEEP {path}, which could not be moved: {why}");
                    stay.insert(path);
                }
                _ => return Err(format!("unexpected line {line:?}").into()),
            }
        }
        for (folder, count) in moved {
            let folder = folder.strip_prefix(self.root).unwrap_or(folder);
            eprintln!("bdev: moved {count} files to {folder}. mv brings one back");
        }
        // What stays is no change, so the next whole sync looks at it again.
        sync.changes.retain(|change| change.new.is_some() || !stay.contains(change.path.as_str()));
        if let Some(last) = record.syncs.last_mut() {
            last.changes.clone_from(&sync.changes);
        }
        let now = self.inventory(sync.changes.iter().map(|change| &change.path))?;
        let mut changes = sync.changes.iter();
        if let Some(change) = changes.find(|c| now.get(&c.path) != c.new.as_ref()) {
            return Err(format!("{} differs from what was installed", change.path).into());
        }
        if sync.only.is_empty() {
            record.commit = Some(sync.commit.clone());
            record.wonderland = Some(sync.wonderland.clone());
            record.guskit.clone_from(&sync.guskit);
            record.breengel.clone_from(&sync.breengel);
            // They are of this commit once `settle_etc` has brought them into /etc.
            record.outstanding = Some(sync.commit.clone());
            record.programs.clear();
        }
        record.programs.extend(programs);
        self.put_record(RECORD, &record)?;
        self.script(&format!("rm -f {}\nsync\n", quote(&self.state(PENDING))))?;
        Ok(record)
    }
}

/// The commands for a new directory. Root's gets no chown: root makes it, and on a machine
/// whose chown fails (Wonderland's before December 25, 2026), the sync that repairs it can
/// then bring a directory too. The inventory after it checks the owner.
pub(super) fn make_directory(stage: &str, mode: &str, uid: u32, gid: u32) -> String {
    let owner = match (uid, gid) {
        (0, 0) => String::new(),
        _ => format!("chown {uid}:{gid} {stage}\n"),
    };
    format!("mkdir {stage}\n{owner}chmod {mode} {stage}\n")
}

/// The ustar header of a file, as POSIX pax defines the format.
fn tar_header(name: &str, node: &Node, mtime: u64) -> Result<[u8; 512]> {
    let Node::File {
        size,
        mode,
        uid,
        gid,
        ..
    } = node
    else {
        return Err("only a file has bytes to send".into());
    };
    let mut header = [0; 512];
    let mut field = |at: usize, text: &str| {
        header[at..at + text.len()].copy_from_slice(text.as_bytes());
    };
    field(0, name);
    field(100, &format!("{mode:0>7}"));
    field(108, &format!("{uid:07o}"));
    field(116, &format!("{gid:07o}"));
    field(124, &format!("{size:011o}"));
    field(136, &format!("{mtime:011o}"));
    // The sum counts its own field as spaces.
    field(148, "        ");
    field(156, "0");
    field(257, "ustar\x0000");
    let sum: u32 = header.iter().map(|&byte| u32::from(byte)).sum();
    header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    Ok(header)
}

/// PATH with e2fsprogs, which Homebrew does not link.
pub(super) fn search_path() -> OsString {
    let mut path = env::var_os("PATH").unwrap_or_default();
    path.push(":/opt/homebrew/opt/e2fsprogs/sbin:/usr/local/opt/e2fsprogs/sbin");
    path
}

/// The lines of a listing as text.
fn lines(listing: &[u8]) -> impl Iterator<Item = String> + '_ {
    let lines = listing.split(|&byte| byte == b'\n');
    lines.filter(|line| !line.is_empty()).map(name_text)
}

/// The SHA-256 of each of `files` under `root`, which a few threads read.
fn digests(root: &Path, files: &[String]) -> Result<Vec<(String, String)>> {
    let next = AtomicUsize::new(0);
    let read = || -> io::Result<Vec<_>> {
        let mut found = Vec::new();
        while let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
            let digest = Sha256::digest(fs::read(root.join(&path[1..]))?);
            found.push((path.clone(), format!("{digest:x}")));
        }
        Ok(found)
    };
    let found: io::Result<Vec<_>> = std::thread::scope(|scope| {
        let threads = [(); 4].map(|()| scope.spawn(read));
        let found = threads.map(|thread| thread.join().expect("a hashing thread"));
        found.into_iter().collect()
    });
    Ok(found?.concat())
}

/// Reuse the sync checkout and its Cargo artifacts across builds.
fn checkout(repo: &Path, source: &Path, commit: &str) -> Result<()> {
    let directory = source.to_str().ok_or("HOME is not UTF-8")?;
    if source.join(".git").exists() {
        if git_state(source)?.dirty {
            return Err(format!("{directory} has local changes; it belongs to bdev").into());
        }
        git(source, &["switch", "--quiet", "--detach", commit])?;
    } else {
        git(
            repo,
            &["worktree", "add", "--quiet", "--detach", directory, commit],
        )?;
    }
    Ok(())
}

/// Read what a layout put under `root`. `owners` is scripts/install-layout.sh's list of what an
/// unprivileged build cannot do: `UID:GID PATH`, and `link PATH NAME` for a hard link whose name
/// APFS cannot hold. That one gets the name that `name_text` gives it.
pub(super) fn layout_tree(root: &Path, owners: &[u8]) -> Result<Tree> {
    let rows: Vec<_> = lines(owners).collect();
    let mut owners = BTreeMap::new();
    for row in &rows {
        match row.split('\t').collect::<Vec<_>>()[..] {
            ["link", path, name] => fs::hard_link(path, name)?,
            [owner, path] => drop(owners.insert(Path::new(path), owner)),
            _ => return Err(format!("unexpected owner line {row:?}").into()),
        }
    }
    let mut files = Vec::new();
    let mut tree = Tree::new();
    let mut pending: Vec<_> = ROOTS.map(|path| root.join(&path[1..])).into();
    pending.extend(Some(root.join("lib")).filter(|path| path.exists()));
    while let Some(file) = pending.pop() {
        let name = file
            .strip_prefix(root)?
            .to_str()
            .ok_or("name is not UTF-8")?;
        let path = format!("/{name}");
        if path == IMAGE_RECORDS {
            continue;
        }
        let metadata = fs::symlink_metadata(&file)?;
        let mode = format!("{:o}", metadata.permissions().mode() & 0o7777);
        let (uid, gid) = owners
            .get(file.as_path())
            .and_then(|owner| owner.split_once(':'))
            .unwrap_or(("0", "0"));
        let (uid, gid) = (uid.parse()?, gid.parse()?);
        let node = if metadata.is_symlink() {
            let target = fs::read_link(&file)?.into_os_string().into_string();
            Node::Link {
                target: target.map_err(|_| format!("{path}: link target is not UTF-8"))?,
            }
        } else if metadata.is_dir() {
            for entry in fs::read_dir(&file)? {
                pending.push(entry?.path());
            }
            Node::Dir { mode, uid, gid }
        } else {
            files.push(path.clone());
            Node::File {
                sha256: String::new(),
                size: metadata.len(),
                mode,
                uid,
                gid,
            }
        };
        let inode = metadata.ino().to_string();
        tree.insert(path, Entry { inode, node });
    }
    for (path, digest) in digests(root, &files)? {
        if let Some(Node::File { sha256, .. }) = tree.get_mut(&path).map(|entry| &mut entry.node) {
            *sha256 = digest;
        }
    }
    Ok(tree)
}

/// Run one step of a build, in `source` and without the network.
fn step(source: &Path, path: &OsString, owners: Option<&str>, words: &[&str]) -> Result<()> {
    eprintln!("bdev: {}", words.join(" "));
    let status = Command::new("/bin/sh")
        .args(["-c", "umask 022; exec \"$@\"", "sh"])
        .arg(source.join(words[0]))
        .args(&words[1..])
        .current_dir(source)
        .env("PATH", path)
        .env("CARGO_NET_OFFLINE", "true")
        .env(
            "CARGO_BUILD_JOBS",
            env::var_os("CARGO_BUILD_JOBS").unwrap_or("8".into()),
        )
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET_DIR")
        .env_remove("BREENIX_RUST_FORK_LIBRARY")
        .env_remove("BREENIX_KD_BUILD_DIR")
        .envs(owners.map(|owners| ("BREENIX_EXT2_OWNERS", owners)))
        .stdin(Stdio::null())
        .stdout(io::stderr())
        .status()?;
    if !status.success() {
        return Err(format!("{} failed ({status})", words.join(" ")).into());
    }
    Ok(())
}

/// The files that no program's build makes: the path on a box of each and its place in the checkout. An older
/// commit can lack them.
pub(super) fn data(source: &Path) -> Result<Vec<(String, PathBuf)>> {
    let mut found = Vec::new();
    let orders = source.join(ORDERS_SOURCE);
    if orders.is_file() {
        found.push((ORDERS.to_owned(), orders));
    }
    let fonts = source.join(FONTS_SOURCE);
    if fonts.is_dir() {
        for entry in fs::read_dir(fonts)? {
            let entry = entry?;
            let name = entry.file_name().into_string();
            let name = name.map_err(|_| "a font's name is not UTF-8")?;
            if name.ends_with(".ttf") {
                found.push((format!("{FONTS}/{name}"), entry.path()));
            }
        }
    }
    if source.join(LICENSES_SOURCE).is_file() {
        let mut command = Command::new("python3");
        command.current_dir(source).args([LICENSES_SOURCE, "--list"]);
        let listing = checked(command.output()?, LICENSES_SOURCE)?;
        for line in String::from_utf8(listing)?.lines() {
            let (name, file) = line.split_once('\t').ok_or("a license without a file")?;
            found.push((format!("{LICENSES}/{name}"), source.join(file)));
        }
    }
    if source.join(CERTIFICATES_SOURCE).is_file() {
        let directory = source.join("target/ca-certificates");
        fs::create_dir_all(&directory)?;
        let mut command = Command::new("python3");
        command.current_dir(source).arg(CERTIFICATES_SOURCE).arg(&directory);
        checked(command.output()?, CERTIFICATES_SOURCE)?;
        found.push((CERTIFICATES.to_owned(), directory.join("ca-certificates.crt")));
    }
    // After the licenses, whose script puts two of the repositories there.
    if source.join(MANUALS_SOURCE).is_file() {
        let directory = source.join("target/manuals");
        if directory.exists() {
            fs::remove_dir_all(&directory)?;
        }
        fs::create_dir_all(&directory)?;
        let mut command = Command::new("python3");
        command.current_dir(source).arg(MANUALS_SOURCE).arg(&directory);
        checked(command.output()?, MANUALS_SOURCE)?;
        let mut folders = vec![directory.clone()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder)? {
                let path = entry?.path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    let name = path.strip_prefix(&directory)?.to_str().ok_or("a page's name is not UTF-8")?;
                    found.push((format!("{MANUALS}/{name}"), path));
                }
            }
        }
    }
    found.sort();
    Ok(found)
}

fn is_page(path: &str) -> bool {
    path.starts_with(MANUALS)
}

/// The paths of a build that no box takes, because only our tests need them, and for a machine on the
/// internet also what that does not take, by the images' own rule.
pub(super) fn left_out(repo: &Path, wanted: &Tree, cloud: bool) -> Result<Vec<String>> {
    let mut child = Command::new("python3")
        .arg(repo.join("scripts/cloud/left_out.py"))
        // `cloud_services` has the machine's own.
        .arg(if cloud { "--takes-services" } else { "--tests" })
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    // It answers as it reads, so a thread writes while this one reads.
    let paths: String = wanted.keys().map(|path| format!("{path}\n")).collect();
    let mut stdin = child.stdin.take().expect("piped");
    let writer = std::thread::spawn(move || stdin.write_all(paths.as_bytes()));
    let output = checked(child.wait_with_output()?, "scripts/cloud/left_out.py")?;
    writer.join().map_err(|_| "a thread panicked")??;
    Ok(String::from_utf8(output)?.lines().map(str::to_owned).collect())
}

/// Give the default service table in `files` only the services that a machine on the internet has, by the
/// image's own rule.
pub(super) fn cloud_services(repo: &Path, files: &Path, wanted: &mut Tree) -> Result<()> {
    let table = format!("{FACTORY}/breenix/services");
    let Some(Entry { node: Node::File { sha256, size, .. }, .. }) = wanted.get_mut(&table) else {
        return Ok(());
    };
    let file = files.join(&table[1..]);
    let mut command = Command::new("python3");
    command.arg(repo.join("scripts/cloud/left_out.py")).arg("--services");
    let kept = command.stdin(fs::File::open(&file)?).output()?;
    let kept = checked(kept, "scripts/cloud/left_out.py --services")?;
    *sha256 = format!("{:x}", Sha256::digest(&kept));
    *size = kept.len() as u64;
    Ok(fs::write(file, kept)?)
}

/// Whether a path that a sync is limited to is one that `data` gives.
fn is_data(name: &str) -> bool {
    [ORDERS, CERTIFICATES].contains(&name) || [FONTS, LICENSES, MANUALS].iter().any(|folder| name.starts_with(folder))
}

/// Lay out the programs in `programs` under `root`, and list their owners in `owners`. With
/// `whole`, the architecture, the other files of an image go there too. A directory `lib` in
/// `programs` becomes /lib.
pub(super) fn lay_out(
    source: &Path,
    root: &str,
    programs: &str,
    owners: &str,
    whole: Option<&str>,
) -> Result<Tree> {
    let words = if let Some(arch) = whole {
        let image = ["scripts/create_ext2_disk.sh", "--arch", arch];
        [&image[..], &["--root", root, "--programs", programs]].concat()
    } else {
        fs::create_dir_all(Path::new(root).join("etc/breenix"))?;
        // The script is not executable.
        let script = ["/bin/sh", "scripts/install-layout.sh"];
        let table = "libs/libbreenix/src/layout.tsv";
        [&script[..], &[root, programs, table]].concat()
    };
    step(source, &search_path(), Some(owners), &words)?;
    // Only a whole image's recipe lays them out, and an old one does not have the text orders.
    for (path, file) in data(source)? {
        let to = PathBuf::from(format!("{root}{path}"));
        let directory = to.parent().ok_or("no directory for a data file")?;
        fs::create_dir_all(directory)?;
        fs::set_permissions(directory, fs::Permissions::from_mode(0o755))?;
        fs::write(&to, fs::read(file)?)?;
        fs::set_permissions(&to, fs::Permissions::from_mode(0o644))?;
    }
    let libraries = Path::new(programs).join("lib");
    if libraries.is_dir() {
        fs::rename(libraries, Path::new(root).join("lib"))?;
    }
    layout_tree(Path::new(root), &fs::read(owners)?)
}

/// Build the shared C library and the loader, and put them in `to`, which is new.
fn libraries(source: &Path, path: &OsString, arch: &str, to: &Path) -> Result<()> {
    let recipe = "userspace/programs/build.sh";
    for part in ["--kd-libc", "--kd-loader"] {
        step(source, path, None, &[recipe, "--arch", arch, part])?;
    }
    let mut built = source.join("userspace/programs/target/kd");
    if arch != "x86_64" {
        built.push(arch);
    }
    let whole = fs::Permissions::from_mode(0o755);
    fs::create_dir_all(to)?;
    fs::set_permissions(to, whole.clone())?;
    for library in LIBRARIES {
        let name = Path::new(library).file_name().ok_or("no library name")?;
        let new = to.join(name);
        fs::write(&new, fs::read(built.join(name))?)?;
        fs::set_permissions(&new, whole.clone())?;
    }
    Ok(())
}

/// The files outside `directory` that its Rust sources name by a path from their own place, as
/// include_bytes!, include_str!, and #[path] do. Cargo's graph has no edge for them.
fn embedded(source: &Path, directory: &str) -> Result<BTreeSet<String>> {
    let mut found = BTreeSet::new();
    let mut pending = vec![PathBuf::from(directory)];
    while let Some(path) = pending.pop() {
        let file = source.join(&path);
        if file.is_dir() {
            for entry in fs::read_dir(file)? {
                let name = entry?.file_name();
                if !["suite", "target", "tests"]
                    .iter()
                    .any(|skip| name == *skip)
                {
                    pending.push(path.join(name));
                }
            }
            continue;
        }
        if path.extension().is_none_or(|extension| extension != "rs") {
            continue;
        }
        let text = String::from_utf8_lossy(&fs::read(file)?).into_owned();
        for quoted in text.split('"').filter(|text| text.starts_with("../")) {
            let mut named = path.clone();
            named.pop();
            let inside = Path::new(quoted).components().all(|part| match part {
                Component::ParentDir => named.pop(),
                part => {
                    named.push(part);
                    true
                }
            });
            if inside && !named.starts_with(directory) && source.join(&named).is_file() {
                let name = named.to_str().ok_or("source path is not UTF-8")?;
                if found.insert(name.to_owned()) {
                    pending.push(named);
                }
            }
        }
    }
    Ok(found)
}

/// Gus Kit and the programs of the commands' workspaces in `source` that an image has, by name. Without
/// `embeds`, their inputs lack the files that their sources embed, which take a while to find.
pub(super) fn sources(source: &Path, embeds: bool) -> Result<BTreeMap<String, Source>> {
    let mut found = BTreeMap::new();
    let mut files: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let guskit = source.join(GUSKIT_APP).exists().then_some(GUSKIT_APP);
    for workspace in WORKSPACES.into_iter().chain(guskit) {
        let metadata = Metadata::load(source, workspace)?;
        let directories = metadata.directories(source)?;
        let mut programs = Vec::new();
        for package in &metadata.packages {
            let directory = directories.get(package.id.as_str());
            if directory.is_some_and(|path| Path::new(path).starts_with(workspace))
                // The one package of Gus Kit's workspace has its program in src/guskit.rs.
                && (workspace == GUSKIT_APP || package.installs())
            {
                programs.push(package);
            }
        }
        let inputs = metadata.inputs(&programs, &directories, false);
        for (package, mut inputs) in programs.into_iter().zip(inputs) {
            for directory in inputs.clone().into_iter().filter(|_| embeds) {
                if !files.contains_key(&directory) {
                    files.insert(directory.clone(), embedded(source, &directory)?);
                }
                inputs.extend(files[&directory].iter().cloned());
            }
            let version = package.version.clone();
            found.insert(package.name.clone(), Source { version, inputs });
        }
    }
    Ok(found)
}

/// The packages that a profile section of their own reaches, and that differ between two texts
/// of a workspace's manifest. None if any other difference can reach every program.
fn resettled<'a>(old: &'a str, new: &'a str) -> Option<BTreeSet<&'a str>> {
    let sections = |text: &'a str| {
        let mut found: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        let mut header = "";
        for line in text.lines().map(str::trim) {
            if line.starts_with('[') {
                header = line;
            // Each new command is one more name in the line of members.
            } else if !line.is_empty() && !line.starts_with('#') && !line.starts_with("members = [")
            {
                found.entry(header).or_default().push(line);
            }
        }
        found
    };
    let (old, new) = (sections(old), sections(new));
    let mut packages = BTreeSet::new();
    for header in old.keys().chain(new.keys()) {
        let [old, new] = [&old, &new].map(|text| text.get(header).map_or(&[][..], Vec::as_slice));
        if old == new {
            continue;
        }
        if *header == "[workspace.dependencies]" {
            // A package that starts or stops using an entry changes its own manifest too.
            let keys = |lines: &[&'a str], others: &[&str]| -> Option<BTreeSet<&'a str>> {
                let only = lines.iter().filter(|line| !others.contains(line));
                only.map(|line| Some(line.split_once('=')?.0.trim()))
                    .collect()
            };
            if !keys(old, new)?.is_disjoint(&keys(new, old)?) {
                return None;
            }
            continue;
        }
        let section = header.strip_prefix("[profile.")?.strip_suffix(']')?;
        let (_, name) = section.split_once(".package.")?;
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-_".contains(&byte);
        if !name.bytes().all(plain) {
            return None;
        }
        packages.insert(name);
    }
    Some(packages)
}

/// The files that differ between two commits of Wonderland, and the directories with one that
/// a program can be built from. A package of `sources` whose settings differ is one of them.
/// None if every program can differ.
pub(super) fn changed_inputs(
    wonderland: &Path,
    from: &str,
    to: &str,
    sources: &BTreeMap<String, Source>,
) -> Result<Option<BTreeSet<String>>> {
    let mut args = vec!["diff", "--name-only", "--no-renames", "-z", from, to, "--"];
    args.extend(["userland", "libs/libvt"]);
    let paths = String::from_utf8(git(wonderland, &args)?)?;
    let shared = "userland/Cargo.toml";
    let mut found = BTreeSet::new();
    for path in paths.split_terminator('\0') {
        if path == shared {
            let text = |commit: &str| -> Result<String> {
                let text = git(wonderland, &["show", &format!("{commit}:{path}")])?;
                Ok(String::from_utf8(text)?)
            };
            let (old, new) = (text(from)?, text(to)?);
            let Some(packages) = resettled(&old, &new) else {
                return Ok(None);
            };
            // Each package has the name of its directory.
            let named = |input: &&String| {
                let name = input.rsplit('/').next();
                name.is_some_and(|name| packages.contains(name))
            };
            let inputs = sources.values().flat_map(|program| &program.inputs);
            found.extend(inputs.filter(named).cloned());
        }
        let tests = |part: Component<'_>| {
            ["suite", "tests"]
                .iter()
                .any(|name| part.as_os_str() == *name)
        };
        if !path.ends_with(".md") && !Path::new(path).components().any(tests) {
            let parents = Path::new(path).ancestors().skip(1).filter_map(Path::to_str);
            found.extend(parents.map(str::to_owned));
        }
        // A program can embed any file.
        found.insert(path.to_owned());
    }
    Ok(Some(found))
}

/// Whether the sources of Gus Kit differ between what the box has and `commit`. An image from before Gus Kit's own
/// checkout names no commit of it, and then they do.
pub(super) fn guskit_differs(source: &Path, record: &Record, commit: &str) -> Result<bool> {
    let program = record.programs.get("guskit");
    if program.is_some_and(|program| program.breenix.is_some()) {
        return Ok(true);
    }
    let from = program.and_then(|program| program.guskit.as_ref());
    let Some(from) = from.or(record.guskit.as_ref()) else {
        return Ok(true);
    };
    let args = ["diff", "--name-only", from, commit, "--", "app/src", "app/Cargo.toml", "libs/*.toml", "libs/*/src/*"];
    Ok(!git(&source.join(GUSKIT), &args)?.is_empty())
}

/// The programs whose sources in Wonderland differ between what the box has and `commit`, and those that a sync by
/// name took from a Breenix commit which does not have all of the box's.
pub(super) fn changed(
    source: &Path,
    record: &Record,
    commit: &str,
    sources: &BTreeMap<String, Source>,
) -> Result<Vec<String>> {
    let wonderland = source.join(WONDERLAND);
    let mut known = BTreeMap::new();
    let mut names = Vec::new();
    for (name, program) in sources.iter().filter(|(name, _)| *name != "guskit") {
        let has = record.programs.get(name);
        let from = has.map(|program| &program.wonderland).or(record.wonderland.as_ref()).ok_or(
            "the box does not say which Wonderland commit its programs are from. \
             Name the commands to sync, or sync everything with --commit origin/main",
        )?;
        if !known.contains_key(from) {
            known.insert(from, changed_inputs(&wonderland, from, commit, sources)?);
        }
        let differs = |changed: &BTreeSet<String>| !changed.is_disjoint(&program.inputs);
        if has.is_some_and(|program| program.breenix.is_some()) || known[from].as_ref().is_none_or(differs) {
            names.push(name.clone());
        }
    }
    not_sent(source, &known.values().flatten().flatten().cloned().collect())?;
    Ok(names)
}

/// Say which of the `changed` directories the programs of userspace/programs use: only a whole sync brings those.
fn not_sent(source: &Path, changed: &BTreeSet<String>) -> Result<()> {
    let manifest = fs::read_to_string(source.join("userspace/programs/Cargo.toml"))?;
    let used = manifest.split('"').filter_map(|text| text.strip_prefix("../../"));
    let shared: Vec<_> = used.filter(|path| changed.contains(*path)).collect();
    if !shared.is_empty() {
        eprintln!(
            "bdev: programs of userspace/programs that use {} are not in this sync; --commit builds them",
            shared.join(", ")
        );
    }
    Ok(())
}

/// The programs that use a library which differs between the BreenGL that the box has them with and `commit`.
pub(super) fn redrawn(
    source: &Path,
    record: &Record,
    commit: &str,
    sources: &BTreeMap<String, Source>,
) -> Result<BTreeSet<String>> {
    // The place in libs/ of what a file of BreenGL belongs to. The commands see its stream as a part of gpu-abi.
    let place = |path: &String| {
        let (library, _) = path.strip_prefix("crates/").unwrap_or(path).split_once('/')?;
        Some(match library {
            "stream" => "libs/gpu-abi".to_owned(),
            "breenix" => "libs/system".to_owned(),
            _ => format!("libs/{library}"),
        })
    };
    let mut known: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    let mut names = BTreeSet::new();
    for (name, program) in sources {
        let has = record.programs.get(name).and_then(|program| program.breengel.as_ref());
        let Some(from) = has.or(record.breengel.as_ref()) else {
            names.insert(name.clone());
            continue;
        };
        if !known.contains_key(from.as_str()) {
            let files = drawing_changes(&source.join(BREENGEL), from, commit, &["crates", "breenix/system"])?;
            known.insert(from, files.iter().filter_map(place).collect());
        }
        if !known[from.as_str()].is_disjoint(&program.inputs) {
            names.insert(name.clone());
        }
    }
    not_sent(source, &known.into_values().flatten().collect())?;
    Ok(names)
}

/// The Breenix commit that a manifest names under a key of package.metadata: `breenix` in Wonderland's placeholder
/// for libbreenix and in Gus Kit, and `programs` in the kernel. Cargo reads the manifest, so any TOML spelling counts.
fn needed(repo: &Path, title: &str, text: &str, key: &str) -> Result<Option<String>> {
    let package = tempfile::tempdir()?;
    let manifest = package.path().join("Cargo.toml");
    // The package alone: its dependencies and programs are not in this directory.
    let mut kept = true;
    let of_package = text.split_inclusive('\n').filter(|line| {
        if line.starts_with('[') {
            kept = line.starts_with("[package");
        }
        kept
    });
    fs::write(&manifest, of_package.collect::<String>())?;
    fs::create_dir(package.path().join("src"))?;
    fs::write(package.path().join("src/lib.rs"), "")?;
    let mut command = Command::new("cargo");
    command.current_dir(repo).args(["metadata", "--no-deps"]);
    command.args(["--format-version", "1", "--offline", "--manifest-path"]);
    let output = checked(command.arg(manifest).output()?, "cargo metadata")?;
    let metadata: Value = libjson::from_slice(&output)?;
    match &metadata["packages"][0]["metadata"][key] {
        Value::Null => Ok(None),
        Value::String(commit) => Ok(Some(commit.clone())),
        other => Err(format!("{title} needs Breenix {other}, which is not a commit").into()),
    }
}

/// Stop if the box's kernel, or the libbreenix to build with, is older than the Breenix
/// commit that this Wonderland or this Gus Kit needs, which its manifest `text` names.
pub(super) fn require(repo: &Path, title: &str, text: &str, kernel: &str, commit: &str) -> Result<()> {
    let Some(needed) = needed(repo, title, text, "breenix")? else {
        return Ok(());
    };
    let parts = [
        (
            "the box runs the kernel of",
            kernel,
            "Install a newer kernel first",
        ),
        (
            "this sync builds with the libbreenix of",
            commit,
            "Sync with --commit origin/main first",
        ),
    ];
    for (part, has, remedy) in parts {
        if !reaches(repo, &needed, has)? {
            return Err(format!(
                "this {title} needs Breenix {needed} or later, and {part} {has}. {remedy}"
            )
            .into());
        }
    }
    Ok(())
}

/// Whether a commit has the one that something needs.
fn reaches(repo: &Path, needed: &str, has: &str) -> Result<bool> {
    let status = Command::new("git")
        .current_dir(repo)
        .args(["merge-base", "--is-ancestor", needed, has])
        .output()?
        .status;
    match status.code() {
        Some(code @ (0 | 1)) => Ok(code == 0),
        _ => Err(format!("cannot compare Breenix {needed} with {has}; run git fetch").into()),
    }
}

/// Stop if the programs of a commit are older than the box's kernel can run.
pub(super) fn require_programs(repo: &Path, kernel: &str, commit: &str) -> Result<()> {
    let manifest = git(repo, &["show", &format!("{kernel}:kernel/Cargo.toml")])
        .map_err(|error| format!("cannot read what the kernel of {kernel} needs: {error}"))?;
    match needed(repo, "the kernel", &String::from_utf8(manifest)?, "programs")? {
        Some(needed) if !reaches(repo, &needed, commit)? => Err(format!(
            "the box runs the kernel of {kernel}, which needs the programs of Breenix {needed} or later, \
             and this sync is of {commit}. Sync with --commit origin/main"
        )
        .into()),
        _ => Ok(()),
    }
}

/// Build the userland as the image does, without the kernel or network. With named commands,
/// build and lay out only their programs. The path of the text orders or of a font names nothing
/// to build, and the path of a library both of them.
pub(super) fn build(
    source: &Path,
    arch: &str,
    only: &[String],
) -> Result<(tempfile::TempDir, Tree)> {
    let path = search_path();
    fs::create_dir_all(source.join("target"))?;
    let files = tempfile::tempdir_in(source.join("target"))?;
    let at = |name: &str| files.path().join(name).display().to_string();
    let (programs, root, owners) = (at("programs"), at("root"), at("owners"));
    let mut recipe = vec!["userspace/programs/build.sh", "--arch", arch];
    let library = |name: &String| LIBRARIES.contains(&name.as_str());
    let named: Vec<_> = only
        .iter()
        .filter(|name| !is_data(name) && !library(name))
        .collect();
    recipe.extend(named.iter().flat_map(|name| ["-p", name.as_str()]));
    recipe.extend(["--stage", &programs]);
    let state = git_state(source)?;
    if only.is_empty() || !only.iter().all(|name| is_data(name)) {
        step(source, &path, None, &["scripts/rust-fork.sh", "sync"])?;
    }
    if only.is_empty() || !named.is_empty() {
        step(source, &path, None, &recipe)?;
    }
    if only.is_empty() || only.iter().any(library) {
        libraries(source, &path, arch, &Path::new(&programs).join("lib"))?;
    }
    let whole = only.is_empty().then_some(arch);
    let mut tree = lay_out(source, &root, &programs, &owners, whole)?;
    if whole.is_none() {
        // The box need not say again what it has of the others.
        let other = |path: &String| is_data(path) && !only.contains(path);
        tree.retain(|path, entry| matches!(entry.node, Node::Dir { .. }) || !other(path));
    }
    // Cargo rewrites a stale lock file, so a clean tree also shows that the locks held.
    if !git_state(source)?.same_checkout(&state) {
        return Err("the build changed its sources".into());
    }
    // The changes name files under this directory.
    for directory in ROOTS.into_iter().chain(["/lib"]) {
        let built = PathBuf::from(format!("{root}{directory}"));
        if directory != "/lib" || built.exists() {
            fs::rename(built, files.path().join(&directory[1..]))?;
        }
    }
    Ok((files, tree))
}

#[derive(Debug)]
pub(super) enum Action {
    Sync {
        /// The Breenix commit, if not the one that the box's userland is at.
        commit: Option<String>,
        wonderland: String,
        /// The commit of Gus Kit, if one was asked for.
        guskit: Option<String>,
        /// The commit of BreenGL, if not the one that the Breenix commit names.
        breengel: Option<String>,
        only: Vec<String>,
    },
    Status,
}

pub(super) fn parse(options: &[String]) -> Result<Action> {
    match options {
        [flag] if flag == "--status" => return Ok(Action::Status),
        _ => {}
    }
    let mut commit = None;
    let (mut wonderland, mut guskit, mut breengel) = (None, None, None);
    let mut only = Vec::new();
    let mut words = options.iter().map(String::as_str);
    while let Some(word) = words.next() {
        let mut value = || {
            let value = words.next().filter(|word| !word.is_empty());
            value.map(str::to_owned).ok_or(USAGE)
        };
        match word {
            "--commit" if commit.is_none() => commit = Some(value()?),
            "--wonderland" if wonderland.is_none() => wonderland = Some(value()?),
            "--guskit" if guskit.is_none() => guskit = Some(value()?),
            "--breengel" if breengel.is_none() => breengel = Some(value()?),
            flag if flag.is_empty() || flag.starts_with('-') => return Err(USAGE.into()),
            command => only.push(command.to_owned()),
        }
    }
    let named = |name: String| -> Result<String> {
        if !Path::new(&name).is_dir() {
            return Ok(name);
        }
        // The checkout that builds has another working directory.
        let path = fs::canonicalize(&name)?.into_os_string();
        Ok(path.into_string().map_err(|_| "a path that is not UTF-8")?)
    };
    Ok(Action::Sync {
        commit,
        wonderland: named(wonderland.unwrap_or_else(|| "main".into()))?,
        guskit: guskit.map(named).transpose()?,
        breengel: breengel.map(named).transpose()?,
        only,
    })
}

/// Whether a Breenix commit takes `title` from a repository of its own, by the `link` that leads to it. A commit from
/// before that link has one in its tree, and can take no other that was `asked` for.
pub(super) fn takes(repo: &Path, commit: &str, link: &str, title: &str, asked: Option<&str>) -> Result<bool> {
    let linked = git(repo, &["ls-tree", commit, "--", link])?.starts_with(b"120000");
    match asked {
        Some(asked) if !linked => Err(format!(
            "Breenix {commit} is from before {title} had a repository of its own, so it cannot \
             take {title} {asked}. Sync the whole userland once with --commit origin/main"
        )
        .into()),
        _ => Ok(linked),
    }
}

fn is_commit(name: &str) -> bool {
    name.len() == 40 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The commit that the running kernel names in /proc/version.
pub(super) fn kernel_commit(remote: &BoxPaths<'_>) -> Result<String> {
    let version = String::from_utf8(remote.run(&["/bin/cat", "/proc/version"])?)?;
    let commit = version
        .trim_end()
        .split_once(" commit=")
        .filter(|(prefix, _)| prefix.starts_with("Breenix version ") && !prefix.contains('\n'))
        .map(|(_, value)| value)
        .ok_or("this box does not report its running kernel's commit; flash it instead")?;
    Ok(commit.strip_suffix("-dirty").unwrap_or(commit).to_owned())
}

/// Prefer the dev VM's image record. A kernel-only flash leaves userland.json
/// alone, so only the running kernel can supply a missing record.
pub(super) fn booted_image(remote: &BoxPaths<'_>, vm: Option<&Path>) -> Result<Image> {
    let commit = if let Some(record) = vm {
        fs::read_to_string(record)?.trim().to_owned()
    } else {
        kernel_commit(remote)?
    };
    if !is_commit(&commit) {
        return Err(
            "the box does not record a valid running kernel commit; flash it instead".into(),
        );
    }
    let mounts = String::from_utf8(remote.run(&["/bin/cat", "/proc/mounts"])?)?;
    let root = mounts
        .lines()
        .filter_map(|line| line.split_once(' '))
        .find(|(_, rest)| rest.starts_with("/ "))
        .ok_or("the box lists no / mount")?
        .0
        .to_owned();
    Ok(Image { commit, root })
}

pub(super) fn command(config: &Path, options: &[String]) -> Result<ExitCode> {
    let action = parse(options)?;
    let vm = testing::vm_image_record(config)?;
    let cloud = testing::cloud(config)?;
    let on_box = |action: &mut dyn FnMut(&Live<'_>, Image) -> Result<()>| {
        testing::with_host(config, |remote| {
            let image = booted_image(remote, vm.as_deref())?;
            action(
                &Live {
                    remote,
                    root: "",
                    tools: TOOLS,
                    vm: vm.is_some(),
                    cloud,
                },
                image,
            )?;
            Ok(ExitCode::SUCCESS)
        })
    };
    let (commit, wonderland, guskit, breengel, only) = match action {
        Action::Status => {
            return on_box(&mut |live, image| {
                let (record, pending) = live.record(&image)?;
                print(&status(&record, pending, &live.outdated()?));
                Ok(())
            });
        }
        Action::Sync {
            commit,
            wonderland,
            guskit,
            breengel,
            only,
        } => (commit, wonderland, guskit, breengel, only),
    };
    let whole = commit.is_some() && only.is_empty();

    let top = String::from_utf8(git(Path::new("."), &["rev-parse", "--show-toplevel"])?)?;
    let repo = Path::new(top.trim_end_matches('\n'));
    let output = |directory: &Path, args: &[&str]| -> Result<String> {
        Ok(String::from_utf8(git(directory, args)?)?
            .trim_end()
            .to_owned())
    };
    let resolve = |name: &str| {
        let revision = format!("{name}^{{commit}}");
        output(
            repo,
            &["rev-parse", "--verify", "--end-of-options", &revision],
        )
    };
    let named = commit.as_deref().map(resolve).transpose()?;
    let home = PathBuf::from(env::var_os("HOME").ok_or("HOME is unset")?);
    let cache = home.join("Library/Caches/breenix-devbox/userland");

    let mut found = None;
    on_box(&mut |live, image| {
        // A record that cannot be read stops the sync before the build.
        let (record, _) = live.record(&image)?;
        // An old kernel does not name its commit.
        let kernel = kernel_commit(live.remote)
            .ok()
            .filter(|name| is_commit(name));
        let kernel = kernel.unwrap_or(image.commit);
        // One request asks for both, so the second costs a sync no round trip.
        let (has, current) = live.data()?;
        // A box can have had the file before syncs made the link.
        if has.contains_key(CERTIFICATES) {
            live.certificates_link()?;
        }
        let arch = match current.trim_end() {
            arch @ ("x86_64" | "aarch64") => arch.to_owned(),
            _ => toolchain_arch(toolchain_id(&current)?).to_owned(),
        };
        found = Some((record, kernel, arch, has, image.root, live.toolchain()?));
        Ok(())
    })?;
    let (mut record, kernel, arch, has, root, toolchain) = found.ok_or("the box said nothing")?;
    let moves = named.is_some() || breengel.is_some();
    let commit = named.or_else(|| record.commit.clone()).ok_or(
        "the box does not say which Breenix commit its programs are from. \
         Sync the whole userland once with --commit origin/main",
    )?;
    require_programs(repo, &kernel, &commit)?;
    // A link's mode. Before it, Breenix had a copy of the commands there.
    if !output(repo, &["ls-tree", &commit, "--", "userland"])?.starts_with("120000") {
        return Err(format!(
            "Breenix {commit} is from before its commands came from a Wonderland checkout. \
             Sync the whole userland once with --commit origin/main"
        )
        .into());
    }
    let takes_guskit = takes(repo, &commit, "guskit", "Gus Kit", guskit.as_deref())?;
    let guskit = takes_guskit.then(|| guskit.unwrap_or_else(|| "main".into()));
    let takes_breengel = takes(repo, &commit, "breengel", "BreenGL", breengel.as_deref())?;
    // A record from before bdev wrote it down.
    record.breengel = record.breengel.or_else(|| pinned(repo, record.commit.as_deref()?));
    let recipe = format!("{commit}:scripts/create_ext2_disk.sh");
    if whole && !output(repo, &["show", &recipe])?.contains("--root)") {
        return Err(format!(
            "Breenix {commit} can lay out a whole userland only in an image. Merge main into it"
        )
        .into());
    }
    if arch == "x86_64" && whole && env::var_os("BREENIX_E6_DEVBOX").is_none() {
        return Err("an x86 box needs BREENIX_E6_DEVBOX, as its image build does".into());
    }
    // Whether a sync of some programs takes them from a commit that does not have all of the box's.
    let behind = !whole
        && record.commit.as_ref().is_some_and(|has| *has != commit && !reaches(repo, has, &commit).unwrap_or(false));
    // What the box has when the sync ends. `etc` is what the reconciliation of /etc left.
    let now = |record: &Record, etc: Option<&[String]>, only: &[String]| {
        let parts = parts(repo, &commit, record, etc, cloud, &kernel, toolchain.as_ref());
        for line in parts.into_iter().chain(older(record, &commit, if behind { only } else { &[] })) {
            eprintln!("bdev: {line}");
        }
    };
    // Each processor's builds have a checkout, so two machines do not wait for each other.
    let source = cache.join(format!("source-{arch}"));
    // The built files are this sync's own copies, so the next build can start while they go out.
    let lock = testing::lock(&cache, &format!("source-{arch}.lock"))?;
    checkout(repo, &source, &commit)?;
    let words = ["scripts/lanes.py", "wonderland", &wonderland];
    step(&source, &search_path(), None, &words)?;
    let wonderland = output(&source.join(WONDERLAND), &["rev-parse", "HEAD"])?;
    let placeholder = ["show", "HEAD:libs/libbreenix/Cargo.toml"];
    let placeholder = output(&source.join(WONDERLAND), &placeholder)?;
    require(repo, "Wonderland", &placeholder, &kernel, &commit)?;
    let guskit = if let Some(guskit) = &guskit {
        let words = ["scripts/lanes.py", "guskit", guskit];
        step(&source, &search_path(), None, &words)?;
        Some(output(&source.join(GUSKIT), &["rev-parse", "HEAD"])?)
    } else {
        None
    };
    let breengel = if takes_breengel {
        let words = ["scripts/lanes.py", "breengel"].into_iter().chain(breengel.as_deref());
        step(&source, &search_path(), None, &words.collect::<Vec<_>>())?;
        Some(output(&source.join(BREENGEL), &["rev-parse", "HEAD"])?)
    } else {
        None
    };
    if moves {
        if let Some(warning) = kernel_warning(repo, &kernel, &commit, breengel.as_deref()) {
            eprintln!("bdev: warning: {warning}");
        }
    }
    let guskit_fits = || -> Result<()> {
        let manifest = ["show", "HEAD:app/Cargo.toml"];
        let manifest = output(&source.join(GUSKIT), &manifest)?;
        require(repo, "Gus Kit", &manifest, &kernel, &commit)
    };
    if guskit.is_some() && (whole || only.iter().any(|name| name == "guskit")) {
        guskit_fits()?;
    }
    let files = data(&source)?;
    let pages: BTreeSet<_> = files.iter().map(|(path, _)| path.clone()).filter(|path| is_page(path)).collect();
    // A sync of some programs brings the text orders and the fonts too, where the box's differ.
    let with_data = |mut only: Vec<String>| -> Result<Vec<String>> {
        for (path, file) in files {
            let digest = format!("{:x}", Sha256::digest(fs::read(file)?));
            if has.get(&path) != Some(&digest) && !only.contains(&path) {
                only.push(path);
            }
        }
        Ok(only)
    };
    let (sources, only, built) = if whole || !only.is_empty() {
        let only = if whole { only } else { with_data(only)? };
        // The build does not wait for what only the record needs.
        let (found, built) = std::thread::scope(|scope| {
            let found = scope.spawn(|| sources(&source, false).map_err(|error| error.to_string()));
            let built = build(&source, &arch, &only);
            (found.join(), built)
        });
        (found.map_err(|_| "a thread panicked")??, only, built?)
    } else {
        let sources = sources(&source, true)?;
        let mut only = changed(&source, &record, &wonderland, &sources)?;
        let redrawn = breengel.as_ref().map(|commit| redrawn(&source, &record, commit, &sources));
        let mut redrawn = redrawn.transpose()?.unwrap_or_default();
        let redraws_guskit = redrawn.remove("guskit");
        redrawn.extend(only);
        only = redrawn.into_iter().collect();
        if let Some(commit) = &guskit {
            if redraws_guskit || guskit_differs(&source, &record, commit)? {
                match guskit_fits() {
                    Ok(()) => only.push("guskit".into()),
                    // The commands can go out without it.
                    Err(error) => eprintln!("bdev: Gus Kit stays as it is: {error}"),
                }
            }
        }
        let only = with_data(only)?;
        if only.is_empty() {
            eprintln!("bdev: no program differs in Wonderland {wonderland}, Gus Kit, and BreenGL");
            let (mut record, mut etc) = (record, None);
            if record.outstanding.is_some() {
                on_box(&mut |live, image| {
                    let (mut found, pending) = live.record(&image)?;
                    etc = live.settle_etc(&mut found, pending, None)?;
                    record = found;
                    Ok(())
                })?;
            }
            report(&record, None);
            now(&record, etc.as_deref(), &only);
            return Ok(ExitCode::SUCCESS);
        }
        let built = build(&source, &arch, &only)?;
        (sources, only, built)
    };
    let (files, mut wanted) = built;
    if cloud || whole {
        for path in left_out(repo, &wanted, cloud)? {
            wanted.remove(&path);
        }
    }
    if cloud {
        if whole && !wanted.keys().any(|path| path.starts_with(FACTORY)) {
            return Err("this checkout's scripts/cloud/left_out.py is older than this bdev, and would take the \
                        defaults of /etc off the box. Merge main into it"
                .into());
        }
        cloud_services(repo, files.path(), &mut wanted)?;
    } else if root.starts_with("gen-") {
        for name in ACCOUNTS {
            wanted.remove(&format!("{FACTORY}/{name}"));
        }
    }
    let ours = if whole { Some(Ours::of(repo, &files.path().join("programs"))?) } else { None };
    drop(lock);
    // A command can be another name of a program. What was built is the program.
    let built = |name: &str| whole || files.path().join(format!("programs/{name}.elf")).exists();
    let programs: BTreeMap<_, _> = sources
        .into_iter()
        .filter(|(name, _)| built(name))
        .map(|(name, Source { version, .. })| {
            let wonderland = wonderland.clone();
            let guskit = guskit.clone().filter(|_| name == "guskit");
            let program = Program {
                wonderland,
                guskit,
                breengel: breengel.clone(),
                breenix: behind.then(|| commit.clone()),
                version,
            };
            (name, program)
        })
        .collect();

    let tests_left = |live: &Live<'_>| -> Result<()> {
        if let Some(line) = ours.as_ref().map(|ours| live.tests_left(ours)).transpose()?.flatten() {
            eprintln!("bdev: {line}");
        }
        Ok(())
    };
    on_box(&mut |live, image| {
        // The box was free for other work during the build.
        let (mut record, stopped) = live.record(&image)?;
        if stopped {
            live.reached(&mut record)?;
            eprintln!("bdev: the last sync stopped partway; this one starts from what it left");
        }
        let (mut found, mut left) = live.survey(&wanted, &only, &record)?;
        // A page that somebody changed stays, and is named below.
        let (gone, same) = live.pages_gone(&record, &pages)?;
        found.extend(gone);
        left.extend(same);
        let mut changes = select(&wanted, &found, &left, &only, &placed(&record, &found))?;
        let stays = live.keep(&mut changes)?;
        for (path, why) in &stays {
            eprintln!("KEEP {path}, {why}");
        }
        for change in &changes {
            let label = match (&change.old, &change.new) {
                (_, None) => "RETIRE",
                (None, _) => "ADD",
                _ => "REPLACE",
            };
            eprintln!(
                "{label} {}",
                String::from_utf8_lossy(&name_bytes(&change.path))
            );
        }
        for path in found.keys().filter(|path| !wanted.contains_key(*path)) {
            let named = stays.contains_key(path) || changes.iter().any(|c| c.path == *path);
            if (only.is_empty() || is_page(path)) && !named {
                eprintln!("KEEP {path}, a file that no recorded sync put there");
            }
        }
        let has = |(name, program)| record.programs.get(name) == Some(program);
        let recorded =
            programs.iter().all(has) && (record.commit.as_ref() == Some(&commit) || !whole);
        if changes.is_empty() && !stopped && recorded {
            eprintln!("bdev: nothing differs");
            // Somebody can have changed a file since, and a sync can have stopped after its programs.
            let etc = live.settle_etc(&mut record, false, whole.then_some(commit.as_str()))?;
            report(&record, None);
            now(&record, etc.as_deref(), &only);
            return tests_left(live);
        }
        let sync = Sync {
            commit: commit.clone(),
            previous_commit: record.commit.clone(),
            time_unix_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)?
                .as_millis()
                .try_into()?,
            wonderland: wonderland.clone(),
            guskit: guskit.clone(),
            breengel: breengel.clone(),
            only: only.clone(),
            changes,
        };
        let installed = live.install(record, sync, files.path(), programs.clone());
        let mut record = installed.map_err(|error| {
            format!("{error}\nrun sync-userland again; it installs what still differs")
        })?;
        // The new programs are in place, so this is what the next start would do.
        let etc = live.settle_etc(&mut record, false, whole.then_some(commit.as_str()))?;
        if let Some(many) = live.many_retired()? {
            eprintln!("bdev: {many}");
        }
        for Outdated { pid, name, files } in live.outdated()? {
            let files = files.join(", ");
            eprintln!("bdev: {name} (process {pid}) still runs the old {files}");
        }
        report(&record, record.syncs.last());
        now(&record, etc.as_deref(), &only);
        tests_left(live)
    })
}

/// The programs that syncs by name took from a commit which does not have all of the box's, and what else is in
/// `only`, which this sync takes from such a `commit`: the record lists no library, and no program of
/// userspace/programs.
pub(super) fn older(record: &Record, commit: &str, only: &[String]) -> Option<String> {
    let short = |name: &str| name.chars().take(12).collect::<String>();
    let mut from: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (name, program) in &record.programs {
        if let Some(commit) = &program.breenix {
            from.entry(commit).or_default().push(name);
        }
    }
    let mut remedies = Vec::new();
    if !from.is_empty() {
        remedies.push("the next sync without names brings forward what the record lists".to_owned());
    }
    let unlisted = |name: &&str| !is_data(name) && !record.programs.contains_key(*name);
    let others: Vec<_> = only.iter().map(String::as_str).filter(unlisted).collect();
    if !others.is_empty() {
        remedies.push(format!("a sync with --commit and no names brings forward {}", others.join(", ")));
        from.entry(commit).or_default().extend(others);
    }
    let from: Vec<_> = from.iter().map(|(commit, names)| format!("{} from {}", names.join(", "), short(commit))).collect();
    (!from.is_empty()).then(|| {
        format!(
            "not from this box's Breenix {} or a later one: {}; {}",
            record.commit.as_deref().map(short).unwrap_or_default(),
            from.join("; "),
            remedies.join(", and ")
        )
    })
}

/// Names what a sync to this commit leaves as the running kernel's commit has it.
pub(super) fn kernel_warning(repo: &Path, kernel: &str, commit: &str, breengel: Option<&str>) -> Option<String> {
    match image_changes(repo, kernel, commit, breengel) {
        Ok(left) if left.is_empty() => None,
        Ok(left) => Some(format!(
            "the box runs the kernel of {kernel}. This sync sends programs only, not what \
             {commit} changes in the kernel or the boot image:\n  {}",
            left.join("\n  ")
        )),
        Err(error) => Some(format!(
            "cannot compare the box's kernel, {kernel}, with {commit}: {error}"
        )),
    }
}

/// The four parts of the box's system, and the commit that each is from: the programs, the files of /etc, the kernel,
/// and the toolchain. Each line says what of a part is still older than `commit`, the sync's. `own` has the files
/// of /etc that are not the defaults, if this sync looked.
pub(super) fn parts(
    repo: &Path,
    commit: &str,
    record: &Record,
    own: Option<&[String]>,
    cloud: bool,
    kernel: &str,
    toolchain: Option<&(String, String)>,
) -> [String; 4] {
    let short = |name: &str| name.chars().take(12).collect::<String>();
    // A commit, and how it stands to this sync's.
    let of = |has: &str| {
        let age = if has == commit {
            ""
        } else if reaches(repo, has, commit).unwrap_or(false) {
            ", older than this sync's"
        } else {
            ", not in this sync's"
        };
        format!("Breenix {}{age}", short(has))
    };

    let mut programs = record.commit.as_deref().map_or("of no known commit".into(), of);
    let named = [("Wonderland", &record.wonderland), ("Gus Kit", &record.guskit), ("BreenGL", &record.breengel)];
    for (name, commit) in named {
        if let Some(commit) = commit {
            programs.push_str(&format!(", {name} {}", short(commit)));
        }
    }
    let other = |(name, program): (&String, &Program)| {
        let as_all = if program.guskit.is_some() {
            program.guskit == record.guskit
        } else {
            Some(&program.wonderland) == record.wonderland.as_ref()
        };
        (!as_all).then(|| name.clone())
    };
    let others: Vec<_> = record.programs.iter().filter_map(other).collect();
    if !others.is_empty() {
        let more = others.len().saturating_sub(8);
        programs.push_str(&format!("; since then by name: {}", others[..others.len() - more].join(", ")));
        if more > 0 {
            programs.push_str(&format!(", and {more} more"));
        }
    }

    // Before a record says of which commit they are, a cloud machine has its image's, because its syncs left them out.
    let programs_too = record.commit.as_ref().filter(|_| !cloud && record.outstanding.is_none());
    let mut files = match (record.factory.as_ref().or(programs_too), &record.outstanding) {
        (Some(commit), _) => of(commit),
        (None, None) => "of its image".into(),
        (None, Some(_)) => "of an older commit".into(),
    };
    if let Some(commit) = &record.outstanding {
        files.push_str(&format!(
            "; those of Breenix {} are on this machine, but not in /etc: the next sync brings them there, or its next start",
            short(commit)
        ));
    }
    if let Some(own) = own.filter(|own| !own.is_empty()) {
        files.push_str(&format!(", but these stay as this machine has them: {}", own.join(", ")));
    }

    // The programs can have another BreenGL than the one that this commit names.
    let breengel = record.breengel.as_deref().filter(|_| record.commit.as_deref() == Some(commit));
    let other = breengel.filter(|has| pinned(repo, commit).is_some_and(|pin| pin != *has));
    let running = if kernel == commit && other.is_none() {
        of(kernel)
    } else {
        match image_changes(repo, kernel, commit, breengel) {
            Ok(_) if kernel == commit => format!("{}, with the BreenGL that it names", of(kernel)),
            Ok(changes) if changes.is_empty() => format!("Breenix {}, the same as this sync's", short(kernel)),
            Ok(_) if reaches(repo, kernel, commit).unwrap_or(false) => {
                format!("{}: a sync brings no kernel", of(kernel))
            }
            _ => of(kernel),
        }
    };

    let compiler = toolchain.map_or("none".into(), |(id, libc)| {
        let arch = id.split('-').next().unwrap_or_default();
        let record = format!("toolchain/rust-host/e6/{arch}.json");
        // The first commit whose record has this C library is the one that it was made at.
        let search = format!("-S{libc}");
        let log = git(repo, &["log", "--format=%H", &search, commit, "--", &record]).unwrap_or_default();
        let log = String::from_utf8_lossy(&log).into_owned();
        let Some(made) = log.lines().last().filter(|_| !libc.is_empty()) else {
            return format!("{id}, of no commit in this sync's history");
        };
        let target = format!("{arch}-breenix.json");
        let sources = ["libs/libbreenix-libc", "libs/libc/src", "rust-fork.toml", "toolchain/targets/e6", &target];
        let same = git(repo, &[&["diff", "--name-only", made, commit, "--"][..], &sources].concat());
        let age = if same.is_ok_and(|paths| paths.is_empty()) {
            ""
        } else {
            ", older than this sync's: what is compiled on this machine gets its libraries"
        };
        format!("{id}, from Breenix {}{age}", short(made))
    });
    [
        format!("programs: {programs}"),
        format!("files of /etc: {files}"),
        format!("kernel: {running}"),
        format!("toolchain: {compiler}"),
    ]
}

fn report(record: &Record, sync: Option<&Sync>) {
    let summary = json!({
        "image": record.image,
        "commit": record.commit,
        "wonderland": record.wonderland,
        "guskit": record.guskit,
        "breengel": record.breengel,
        "sync": sync,
    });
    print(&summary);
}

/// The last complete sync with its commit, the sync that stopped partway, if one did, and
/// the processes that run an old file.
pub(super) fn status(record: &Record, pending: bool, outdated: &[Outdated]) -> Value {
    let mut done = record.syncs.iter().rev();
    let interrupted = if pending { done.next() } else { None };
    json!({
        "image": record.image,
        "commit": record.commit,
        "wonderland": record.wonderland,
        "guskit": record.guskit,
        "breengel": record.breengel,
        "programs": record.programs,
        "sync": done.next(),
        "interrupted": interrupted,
        "outdated": outdated,
    })
}

fn print(summary: &Value) {
    println!("{summary:#}");
}
