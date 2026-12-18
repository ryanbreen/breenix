//! Update a box's userland in place. The target commit's own image recipe builds
//! the root on the Mac. The files and links that differ from the box's /bin, /sbin
//! and /usr are renamed into the running root. The kernel keeps running, so a commit
//! that changes the kernel's inputs is refused.

use super::{checked, git, git_state, sync, toolchain_arch, toolchain_id, BoxPaths, SyncManifest};
use super::{TOOLCHAIN, USAGE};
use crate::testing;
use bsync::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const STATE: &str = "/var/lib/btest";
/// Beside btest's installed.json, whose readers expect one history per package.
const RECORD: &str = "userland-sync.json";
const PENDING: &str = "userland-sync.next";
const PREVIOUS: &str = "sync-prev";
/// Syncs whose replaced bytes stay on the box.
const KEEP: usize = 3;
const TOOLS: &str = "/bin:/usr/bin:/sbin:/usr/sbin";
const ROOTS: [&str; 3] = ["/bin", "/sbin", "/usr"];
/// Records of the image itself: its generation, inventory, and selected toolchain.
const IMAGE_RECORDS: &str = "/usr/lib/breenix";
/// A command belongs in one of these. PATH lists several, so a moved command's old copy goes.
const COMMANDS: [&str; 4] = ["/bin", "/sbin", "/usr/bin", "/usr/sbin"];

/// What the boot image holds besides the userland: the kernel, the files it compiles
/// from outside kernel/, its linker and assembler, the x86 boot configuration, the
/// R240's boot manager, and the toolchain runtime in /lib. A test compares the list with the kernel's sources.
pub(super) const IMAGE_INPUTS: [&str; 29] = [
    "kernel",
    "libs/arm64-boot-contract",
    "libs/breengel-abi",
    "libs/breenix-logo",
    "libs/gpu-abi",
    "libs/input-abi",
    "libs/libpixcheck",
    "libs/screen-capture",
    "libs/ufs-abi",
    "libs/libbreenix/src/auxv.rs",
    "libs/libbreenix/src/clock_page.rs",
    "libs/libbreenix/src/clock_slew.rs",
    "libs/libbreenix/src/console_font.rs",
    "libs/libbreenix/src/crypto/sha256.rs",
    "libs/libbreenix/src/kd.rs",
    "aarch64-breenix-kernel.json",
    ".cargo",
    "rust-toolchain.toml",
    "scripts/kernel-link.sh",
    "toolchain/bas",
    "toolchain/bobj",
    "toolchain/rust-host/e6",
    "docs/gui/provenance/kepler-toolchain.sha256.json",
    "scripts/metal/efi-stub",
    "build.rs",
    "docs/boot-path.json",
    "docs/metal/boot-path.json",
    "tools/breenix-runs/Sources/BreenixRuns/Resources/boot-stages-aarch64.json",
    "tools/breenix-runs/Sources/BreenixRuns/Resources/boot-stages-x86_64.json",
];

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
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

/// Absolute path on the box to what is there.
pub(super) type Tree = BTreeMap<String, Node>;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(super) struct Change {
    pub name: String,
    pub path: String,
    pub old: Option<Node>,
    pub new: Option<Node>,
}

/// The booted system: the commit it was built from and the source of its / mount.
/// The records of a system that another image has replaced no longer apply.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(super) struct Image {
    pub commit: String,
    pub root: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Sync {
    pub commit: String,
    /// The box's userland commit before this sync, restored by a rollback.
    pub previous_commit: String,
    pub time_unix_ms: u64,
    /// The commands named with --only. Such a sync leaves the box's commit alone.
    pub only: Vec<String>,
    pub changes: Vec<Change>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Record {
    pub image: Image,
    /// The commit the whole userland is at.
    pub commit: String,
    pub syncs: Vec<Sync>,
}

/// The paths a sync cannot deliver that differ between two commits.
pub(super) fn image_changes(repo: &Path, base: &str, target: &str) -> Result<Vec<String>> {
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
    Ok(paths)
}

/// What the recorded syncs last put at each path.
pub(super) fn placed(record: &Record) -> Tree {
    let mut tree = Tree::new();
    for change in record.syncs.iter().flat_map(|sync| &sync.changes) {
        match &change.new {
            Some(node) => tree.insert(change.path.clone(), node.clone()),
            None => tree.remove(&change.path),
        };
    }
    tree
}

/// The wanted paths that the link at `path` needs: its target and the directories above it.
fn behind(wanted: &Tree, path: &str) -> Vec<String> {
    let Some(Node::Link { target }) = wanted.get(path) else {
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

/// The differences to install. Directories are created when missing and otherwise left alone.
/// An old copy of a moved command goes only if it is still what a recorded sync put there.
pub(super) fn select(
    wanted: &Tree,
    live: &Tree,
    only: &[String],
    placed: &Tree,
) -> Result<Vec<Change>> {
    let name = |path: &str| path.rsplit('/').next().unwrap_or_default().to_owned();
    // The same names also label links in other directories, which may not exist on the box yet.
    let is = |path: &str, command: &str| {
        path.rsplit_once('/')
            .is_some_and(|(parent, name)| COMMANDS.contains(&parent) && name == command)
    };
    for command in only {
        if !wanted.keys().any(|path| is(path, command)) {
            return Err(format!("the target commit installs no {command:?}").into());
        }
    }
    let mut chosen = candidates(wanted);
    chosen.retain(|path| only.iter().any(|command| is(path, command)));
    let mut links: Vec<_> = chosen.iter().cloned().collect();
    while let Some(link) = links.pop() {
        for path in behind(wanted, &link) {
            if chosen.insert(path.clone()) {
                links.push(path);
            }
        }
    }
    let mut changes = Vec::new();
    let moved = candidates(wanted)
        .into_iter()
        .filter(|path| !wanted.contains_key(path))
        .filter(|path| {
            live.get(path)
                .is_some_and(|node| placed.get(path) == Some(node))
        })
        .map(|path| (path, None));
    let installed = wanted.iter().map(|(path, node)| (path.clone(), Some(node)));
    for (path, new) in installed.chain(moved) {
        let old = live.get(&path);
        if old == new || !only.is_empty() && !chosen.contains(&path) {
            continue;
        }
        match (old, new) {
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

/// The paths to look at on the box: the wanted ones, and their names in each command directory.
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

fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Where a sync's change waits, in the directory it will be renamed within. The sync's
/// time and the change's place in its record make the name that sync's own.
pub(super) fn staged(path: &str, time_unix_ms: u64, index: usize) -> String {
    let (parent, _) = path.rsplit_once('/').expect("absolute path");
    format!("{parent}/.bdev-{time_unix_ms}-{index}")
}

const FUNCTIONS: &str = r#"
fail() { printf 'bdev: %s\n' "$*" >&2; exit 1; }
look() {
    if [ -L "$1" ]; then
        target=$(readlink "$1")
        printf 'link\t%s\t%s\n' "$1" "$target"
    elif [ -d "$1" ]; then
        meta=$(stat -c '%a %u %g' "$1")
        printf 'dir\t%s\t%s\n' "$1" "$meta"
    elif [ -f "$1" ]; then
        meta=$(stat -c '%a %u %g %s' "$1")
        sum=$(sha256sum < "$1")
        printf 'file\t%s\t%s %s\n' "$1" "$meta" "${sum%% *}"
    elif [ -e "$1" ]; then
        printf 'other\t%s\t\n' "$1"
    fi
}
# bput checks the live bytes against the record and replaces an earlier copy whole.
keep() { bput "$2" "$3" "$4" 600 < "$1"; }
restore() {
    [ -f "$1" ] || fail "the previous bytes are no longer kept: $1"
    bput "$2" "$3" "$4" "$5" < "$1"
}
place() {
    [ ! -d "$2" ] || fail "expected a file or link: $2"
    mv -f "$1" "$2"
}
"#;

/// Root's view of the box. Tests give it a directory instead of / and their own tools.
pub(super) struct Live<'a> {
    pub remote: &'a BoxPaths<'a>,
    pub root: &'a str,
    pub tools: &'a str,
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

    fn put(&self, path: &str, source: Stdio, size: u64, sha256: &str, mode: u32) -> Result<()> {
        let output = self
            .remote
            .ssh(&[
                "/usr/bin/sudo",
                "-n",
                "/bin/bput",
                path,
                &size.to_string(),
                sha256,
                &format!("{:o}", mode & 0o777),
            ])
            .stdin(source)
            .output()?;
        checked(output, &format!("upload {path}")).map(drop)
    }

    fn put_record(&self, name: &str, record: &Record) -> Result<()> {
        let mut bytes = serde_json::to_vec_pretty(record)?;
        bytes.push(b'\n');
        let mut file = tempfile::tempfile()?;
        file.write_all(&bytes)?;
        io::Seek::rewind(&mut file)?;
        let digest = format!("{:x}", Sha256::digest(&bytes));
        self.put(
            &self.state(name),
            file.into(),
            bytes.len() as u64,
            &digest,
            0o644,
        )
    }

    pub fn inventory<'p>(&self, paths: impl IntoIterator<Item = &'p String>) -> Result<Tree> {
        let body: String = paths
            .into_iter()
            .map(|path| format!("look {}\n", quote(&self.at(path))))
            .collect();
        let mut tree = Tree::new();
        let listing = self.script(&body)?;
        for line in listing
            .split(|&byte| byte == b'\n')
            .filter(|line| !line.is_empty())
        {
            let fields: Vec<_> = line
                .splitn(3, |&byte| byte == b'\t')
                .map(name_text)
                .collect();
            let line = name_text(line);
            let [kind, path, detail] = &fields[..] else {
                return Err(format!("unexpected listing line {line:?}").into());
            };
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
            tree.insert(path.into(), node);
        }
        Ok(tree)
    }

    /// The record for this image, and whether a sync or rollback stopped before its end.
    pub fn record(&self, image: &Image) -> Result<(Record, bool)> {
        let (pending, done) = (self.state(PENDING), self.state(RECORD));
        let bytes = self.script(&format!(
            "if [ -f {0} ]; then echo pending; cat {0}; elif [ -f {1} ]; then echo done; cat {1}; fi",
            quote(&pending),
            quote(&done)
        ))?;
        let fresh = Record {
            image: image.clone(),
            commit: image.commit.clone(),
            syncs: Vec::new(),
        };
        if bytes.is_empty() {
            return Ok((fresh, false));
        }
        let text = String::from_utf8(bytes)?;
        let (state, json) = text.split_once('\n').ok_or("invalid sync record")?;
        let record: Record = serde_json::from_str(json)?;
        if record.image != *image {
            return Ok((fresh, false));
        }
        Ok((record, state == "pending"))
    }

    /// Put each change's `new` node in place. `files` holds the new bytes, by path.
    pub fn install(&self, mut record: Record, sync: Sync, files: &Path) -> Result<Record> {
        let changes = sync.changes.clone();
        let time = sync.time_unix_ms;
        // A rollback removes these names once the record below claims them.
        let names = changes.iter().enumerate();
        let names: Vec<_> = names.map(|(i, c)| staged(&c.path, time, i)).collect();
        if let Some(name) = self.inventory(&names)?.keys().next() {
            return Err(format!("{name} already exists on the box").into());
        }
        let previous = self.state(PREVIOUS);
        let mut prepare = format!("mkdir -p -m 700 {}\n", quote(&previous));
        let mut kept = BTreeSet::new();
        for change in &changes {
            match &change.new {
                Some(Node::Dir { mode, uid, gid }) => prepare.push_str(&format!(
                    "mkdir {0}\nchown {uid}:{gid} {0}\nchmod {mode} {0}\n",
                    quote(&self.at(&change.path))
                )),
                // Applets share one copy.
                _ => match &change.old {
                    Some(Node::File { sha256, size, .. }) if kept.insert(sha256) => {
                        prepare.push_str(&format!(
                            "keep {} {} {size} {sha256}\n",
                            quote(&self.at(&change.path)),
                            quote(&format!("{previous}/{sha256}"))
                        ));
                    }
                    _ => {}
                },
            }
        }
        if sync.only.is_empty() {
            record.commit = sync.commit.clone();
        }
        record.syncs.push(sync);
        // Until the last script renames this copy into place, a rollback undoes
        // whatever part of the sync was done.
        self.put_record(PENDING, &record)?;
        self.script(&prepare)?;

        let mut first: BTreeMap<String, String> = BTreeMap::new();
        let mut finish = String::new();
        let mut commit = String::new();
        for (change, stage) in changes.iter().zip(&names) {
            let path = self.at(&change.path);
            let stage = self.at(stage);
            match &change.new {
                Some(Node::File {
                    sha256,
                    size,
                    mode,
                    uid,
                    gid,
                }) => {
                    let bits = u32::from_str_radix(mode, 8)?;
                    // Applets are one file under many names. Send it once and link it.
                    let identity = format!("{sha256} {mode} {uid} {gid}");
                    if let Some(source) = first.get(&identity) {
                        finish.push_str(&format!("ln -f {} {}\n", quote(source), quote(&stage)));
                    } else {
                        let file = fs::File::open(files.join(&change.path[1..]))?;
                        self.put(&stage, file.into(), *size, sha256, bits)?;
                        finish.push_str(&metadata(&stage, bits, *uid, *gid));
                        first.insert(identity, stage.clone());
                    }
                }
                Some(Node::Link { target }) => finish.push_str(&symlink(target, &stage)),
                Some(Node::Dir { .. }) => continue,
                Some(Node::Other) => return Err("unsupported file type".into()),
                None => {
                    commit.push_str(&format!("rm -f {}\n", quote(&path)));
                    continue;
                }
            }
            commit.push_str(&format!("place {} {}\n", quote(&stage), quote(&path)));
        }
        self.script(&finish)?;
        self.script(&commit)?;
        let now = self.inventory(changes.iter().map(|change| &change.path))?;
        if let Some(change) = changes.iter().find(|c| now.get(&c.path) != c.new.as_ref()) {
            return Err(format!("{} differs from what was installed", change.path).into());
        }
        let kept: BTreeSet<_> = record
            .syncs
            .iter()
            .rev()
            .take(KEEP)
            .flat_map(|sync| &sync.changes)
            .filter_map(|change| match &change.old {
                Some(Node::File { sha256, .. }) => Some(sha256.as_str()),
                _ => None,
            })
            .collect();
        let kept = kept.into_iter().collect::<Vec<_>>().join(" ");
        self.script(&format!(
            "mv -f {} {}\nsync\nfor old in $(ls {previous}); do\ncase ' {kept} ' in *\" $old \"*) ;; *) rm -f {previous}/\"$old\";; esac\ndone",
            quote(&self.state(PENDING)),
            quote(&self.state(RECORD)),
            previous = quote(&previous),
        ))?;
        Ok(record)
    }

    /// What to do about a sync that failed, from what the box recorded of it.
    pub fn advice(&self, image: &Image, sync: &Sync) -> &'static str {
        let Ok((record, _)) = self.record(image) else {
            return "the box's record cannot be read; see sync-userland --status once it can";
        };
        let last = record.syncs.last().map(|last| last.time_unix_ms);
        if last == Some(sync.time_unix_ms) {
            "undo this sync with sync-userland --rollback"
        } else {
            "this sync stopped before it replaced any file; there is nothing to undo"
        }
    }

    /// Undo the last sync. It can be repeated after an interruption.
    pub fn rollback(&self, image: &Image) -> Result<(Record, Sync)> {
        let (mut record, _) = self.record(image)?;
        let sync = record.syncs.pop().ok_or("no userland sync to roll back")?;
        let live = self.inventory(sync.changes.iter().map(|change| &change.path))?;
        let differs: Vec<_> = sync
            .changes
            .iter()
            .filter(|c| {
                let now = live.get(&c.path);
                now != c.old.as_ref() && now != c.new.as_ref()
            })
            .map(|change| change.path.as_str())
            .collect();
        if !differs.is_empty() {
            return Err(format!(
                "changed on the box since the sync, so nothing was rolled back: {}",
                differs.join(", ")
            )
            .into());
        }
        let mut first: BTreeMap<String, String> = BTreeMap::new();
        let (mut prepare, mut commit, mut directories) =
            (String::new(), String::new(), String::new());
        for (index, change) in sync.changes.iter().enumerate() {
            let path = self.at(&change.path);
            let stage = self.at(&staged(&change.path, sync.time_unix_ms, index));
            // An interrupted sync can leave its own upload here.
            if !matches!(change.new, Some(Node::Dir { .. })) {
                prepare.push_str(&format!("rm -f {}\n", quote(&stage)));
            }
            if live.get(&change.path) == change.old.as_ref() {
                continue;
            }
            match (&change.old, &change.new) {
                (
                    Some(Node::File {
                        sha256,
                        size,
                        mode,
                        uid,
                        gid,
                    }),
                    _,
                ) => {
                    let bits = u32::from_str_radix(mode, 8)?;
                    // Restore applets as install places them: one file under many names.
                    let identity = format!("{sha256} {mode} {uid} {gid}");
                    if let Some(source) = first.get(&identity) {
                        prepare.push_str(&format!("ln -f {} {}\n", quote(source), quote(&stage)));
                    } else {
                        prepare.push_str(&format!(
                            "restore {} {} {size} {sha256} {:o}\n",
                            quote(&self.state(&format!("{PREVIOUS}/{sha256}"))),
                            quote(&stage),
                            bits & 0o777
                        ));
                        prepare.push_str(&metadata(&stage, bits, *uid, *gid));
                        first.insert(identity, stage.clone());
                    }
                }
                (Some(Node::Link { target }), _) => prepare.push_str(&symlink(target, &stage)),
                // Keep a directory that something else has since used.
                (None, Some(Node::Dir { .. })) => {
                    directories.insert_str(0, &format!("rmdir {} || :\n", quote(&path)));
                    continue;
                }
                (None, _) => {
                    commit.push_str(&format!("rm -f {}\n", quote(&path)));
                    continue;
                }
                _ => return Err("unsupported file type in the record".into()),
            }
            commit.push_str(&format!("place {} {}\n", quote(&stage), quote(&path)));
        }
        self.script(&prepare)?;
        self.script(&(commit + &directories))?;
        record.commit = sync.previous_commit.clone();
        self.put_record(RECORD, &record)?;
        self.script(&format!("rm -f {}\nsync", quote(&self.state(PENDING))))?;
        Ok((record, sync))
    }
}

/// bput publishes as root with permission bits only.
fn metadata(path: &str, bits: u32, uid: u32, gid: u32) -> String {
    if (uid, gid) == (0, 0) && bits & !0o777 == 0 {
        return String::new();
    }
    format!("chown {uid}:{gid} {0}\nchmod {bits:o} {0}\n", quote(path))
}

fn symlink(target: &str, stage: &str) -> String {
    format!("rm -f {1}\nln -s {0} {1}\n", quote(target), quote(stage))
}

/// PATH with e2fsprogs, which Homebrew does not link.
pub(super) fn search_path() -> OsString {
    let mut path = env::var_os("PATH").unwrap_or_default();
    path.push(":/opt/homebrew/opt/e2fsprogs/sbin:/usr/local/opt/e2fsprogs/sbin");
    path
}

/// Read /bin, /sbin and /usr out of a packed image. The files land under `files`.
pub(super) fn image_tree(image: &Path, files: &Path, path: &OsString) -> Result<Tree> {
    let debugfs = |request: &[OsString]| -> Result<Vec<u8>> {
        let mut command = Command::new("debugfs");
        command.env("PATH", path).args(request).arg(image);
        checked(command.output()?, "debugfs")
    };
    let mut dump = OsString::from(format!("rdump {} ", ROOTS.join(" ")));
    dump.push(files);
    debugfs(&["-R".into(), dump])?;

    let mut tree = Tree::new();
    let mut level: Vec<String> = ROOTS.map(String::from).into();
    while !level.is_empty() {
        let mut requests = tempfile::NamedTempFile::new()?;
        for directory in &level {
            writeln!(requests, "ls -p \"{directory}\"")?;
        }
        let listing = debugfs(&["-f".into(), requests.path().into()])?;
        let mut pending: BTreeSet<_> = level.drain(..).collect();
        let mut directory = String::new();
        for line in listing
            .split(|&byte| byte == b'\n')
            .filter(|line| !line.is_empty())
        {
            let line = name_text(line);
            if let Some(request) = line.strip_prefix("debugfs: ls -p \"") {
                directory = request.trim_end_matches('"').into();
                continue;
            }
            let fields: Vec<_> = line.split('/').collect();
            let ["", inode, mode, uid, gid, name, _, ""] = fields[..] else {
                return Err(format!("unexpected debugfs line {line:?}").into());
            };
            let mode = u32::from_str_radix(mode, 8)?;
            let (uid, gid) = (uid.parse()?, gid.parse()?);
            let bits = format!("{:o}", mode & 0o7777);
            if name == "." {
                pending.remove(&directory);
                tree.insert(
                    directory.clone(),
                    Node::Dir {
                        mode: bits,
                        uid,
                        gid,
                    },
                );
                continue;
            }
            let path = format!("{directory}/{name}");
            if name == ".." || path == IMAGE_RECORDS {
                continue;
            }
            let file = files.join(&path[1..]);
            let node = match mode >> 12 {
                0o04 => {
                    level.push(path);
                    continue;
                }
                0o10 => {
                    // One suite fixture is a hard link whose name APFS cannot hold.
                    if name_bytes(name) != name.as_bytes() {
                        let dump = format!("dump <{inode}> {}", file.display());
                        debugfs(&["-R".into(), dump.into()])?;
                    }
                    let bytes = fs::read(&file)?;
                    Node::File {
                        sha256: format!("{:x}", Sha256::digest(&bytes)),
                        size: bytes.len() as u64,
                        mode: bits,
                        uid,
                        gid,
                    }
                }
                0o12 => Node::Link {
                    target: fs::read_link(&file)?
                        .into_os_string()
                        .into_string()
                        .map_err(|_| format!("{path}: link target is not UTF-8"))?,
                },
                _ => return Err(format!("unsupported file type in the image: {path}").into()),
            };
            tree.insert(path, node);
        }
        if let Some(missing) = pending.first() {
            return Err(format!("the image has no directory {missing}").into());
        }
    }
    Ok(tree)
}

/// Check the commit out where each sync builds. rustc's crate hashes depend on the
/// source path, so building in one place keeps an unchanged command's bytes unchanged.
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

/// Run the image recipe that scripts/vm-persistent.sh runs, without the kernel or network.
fn build(source: &Path, arch: &str) -> Result<(tempfile::TempDir, Tree)> {
    let path = search_path();
    let recipe: [&[&str]; 3] = [
        &["scripts/rust-fork.sh", "sync"],
        &["userspace/programs/build.sh", "--arch", arch],
        &["scripts/create_ext2_disk.sh", "--arch", arch],
    ];
    let state = git_state(source)?;
    for words in recipe {
        eprintln!("bdev: {}", words.join(" "));
        let status = Command::new("/usr/bin/nice")
            .args(["-n", "15"])
            .arg(source.join(words[0]))
            .args(&words[1..])
            .current_dir(source)
            .env("PATH", &path)
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_BUILD_JOBS", "8")
            .env("BREENIX_REPRODUCIBLE_EXT2", "1")
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("CARGO_BUILD_TARGET_DIR")
            .env_remove("BREENIX_RUST_FORK_LIBRARY")
            .stdin(Stdio::null())
            .stdout(io::stderr())
            .status()?;
        if !status.success() {
            return Err(format!("{} failed ({status})", words[0]).into());
        }
    }
    // Cargo rewrites a stale lock file, so a clean tree also shows that the locks held.
    if git_state(source)? != state {
        return Err("the build changed its sources".into());
    }
    let image = source.join(if arch == "aarch64" {
        "target/ext2-aarch64.img"
    } else {
        "target/ext2.img"
    });
    let files = tempfile::tempdir_in(source.join("target"))?;
    let tree = image_tree(&image, files.path(), &path)?;
    Ok((files, tree))
}

enum Action {
    Sync {
        commit: String,
        only: Vec<String>,
        dry_run: bool,
    },
    Rollback,
    Status,
}

fn parse(options: &[String]) -> Result<Action> {
    match options {
        [flag] if flag == "--rollback" => return Ok(Action::Rollback),
        [flag] if flag == "--status" => return Ok(Action::Status),
        _ => {}
    }
    let mut commit = None;
    let mut only = Vec::new();
    let mut dry_run = false;
    let mut words = options.iter().map(String::as_str);
    while let Some(flag) = words.next() {
        match flag {
            "--dry-run" => dry_run = true,
            "--commit" if commit.is_none() => commit = Some(words.next().ok_or(USAGE)?.to_owned()),
            "--only" => only.push(words.next().ok_or(USAGE)?.to_owned()),
            _ => return Err(USAGE.into()),
        }
    }
    Ok(Action::Sync {
        commit: commit.unwrap_or_else(|| "origin/main".into()),
        only,
        dry_run,
    })
}

/// The commit the booted image was built from: the dev VM's record beside its SSH
/// configuration. No other box can name its running kernel's commit. Its
/// userland.json does not count, because a kernel-only flash leaves that file alone.
pub(super) fn booted_image(remote: &BoxPaths<'_>, vm: Option<&Path>) -> Result<Image> {
    let record = vm.ok_or(
        "this box does not report its running kernel's commit, so a sync cannot tell \
         whether the kernel would have to change; flash it instead",
    )?;
    let commit = fs::read_to_string(record)?.trim().to_owned();
    if commit.len() != 40 || !commit.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("the box does not record the commit of its image".into());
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
    let on_box = |action: &mut dyn FnMut(&Live<'_>, Image) -> Result<()>| {
        testing::with_host(config, |remote| {
            let image = booted_image(remote, vm.as_deref())?;
            action(
                &Live {
                    remote,
                    root: "",
                    tools: TOOLS,
                },
                image,
            )?;
            Ok(ExitCode::SUCCESS)
        })
    };
    let (commit, only, dry_run) = match action {
        Action::Status => {
            return on_box(&mut |live, image| {
                let (record, pending) = live.record(&image)?;
                print(&status(&record, pending))
            });
        }
        Action::Rollback => {
            return on_box(&mut |live, image| {
                let (record, sync) = live.rollback(&image)?;
                report(&record, Some(&sync))
            });
        }
        Action::Sync {
            commit,
            only,
            dry_run,
        } => (commit, only, dry_run),
    };

    let top = String::from_utf8(git(Path::new("."), &["rev-parse", "--show-toplevel"])?)?;
    let repo = Path::new(top.trim_end_matches('\n'));
    let revision = format!("{commit}^{{commit}}");
    let commit = git(
        repo,
        &["rev-parse", "--verify", "--end-of-options", &revision],
    )?;
    let commit = String::from_utf8(commit)?.trim_end().to_owned();
    let home = PathBuf::from(env::var_os("HOME").ok_or("HOME is unset")?);
    let cache = home.join("Library/Caches/breenix-devbox/userland");
    let _build = testing::lock_workspace(&cache)?;

    let mut arch = String::new();
    on_box(&mut |live, image| {
        ready(live, repo, &image, &commit)?;
        let current = live
            .remote
            .run(&["/bin/cat", &format!("{TOOLCHAIN}/CURRENT")])?;
        arch = toolchain_arch(toolchain_id(&String::from_utf8(current)?)?).to_owned();
        Ok(())
    })?;
    if arch == "x86_64" && env::var_os("BREENIX_E6_DEVBOX").is_none() {
        return Err("an x86 box needs BREENIX_E6_DEVBOX, as its image build does".into());
    }
    let source = cache.join("source");
    checkout(repo, &source, &commit)?;
    let state = git_state(&source)?;
    if !state.ancestor_of_main {
        return Err(format!("{commit} is not on origin/main").into());
    }
    let (files, wanted) = build(&source, &arch)?;

    on_box(&mut |live, image| {
        // The box was free for other work during the build.
        let record = ready(live, repo, &image, &commit)?;
        let found = live.inventory(&candidates(&wanted))?;
        let changes = select(&wanted, &found, &only, &placed(&record))?;
        for change in &changes {
            let label = match (&change.old, &change.new) {
                (_, None) => "REMOVE",
                (None, _) => "ADD",
                _ => "REPLACE",
            };
            eprintln!(
                "{label} {}",
                String::from_utf8_lossy(&name_bytes(&change.path))
            );
        }
        for path in found.keys().filter(|path| !wanted.contains_key(*path)) {
            if only.is_empty() && !changes.iter().any(|change| change.path == *path) {
                eprintln!("KEEP {path}, which no recorded sync installed");
            }
        }
        if changes.is_empty() && (record.commit == commit || !only.is_empty()) {
            eprintln!("bdev: nothing differs");
            return report(&record, None);
        }
        if dry_run {
            eprintln!("bdev: {} changes, none made", changes.len());
            return report(&record, None);
        }
        let manifest = SyncManifest::load()?;
        let layout = manifest.layout(&source)?;
        sync(
            &source,
            live.remote,
            true,
            &manifest,
            &layout.roots,
            git_state(&source)?,
        )?;
        let sync = Sync {
            commit: commit.clone(),
            previous_commit: record.commit.clone(),
            time_unix_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)?
                .as_millis()
                .try_into()?,
            only: only.clone(),
            changes,
        };
        let record = live
            .install(record, sync.clone(), files.path())
            .map_err(|error| format!("{error}\n{}", live.advice(&image, &sync)))?;
        report(&record, Some(&sync))
    })
}

/// The box's record, once its image and last sync allow a sync to this commit.
fn ready(live: &Live<'_>, repo: &Path, image: &Image, commit: &str) -> Result<Record> {
    let (record, pending) = live.record(image)?;
    if pending {
        return Err("the last sync stopped partway; undo it with sync-userland --rollback".into());
    }
    let blocked = image_changes(repo, &image.commit, commit)?;
    if !blocked.is_empty() {
        return Err(format!(
            "{commit} changes what the boot image holds since the box's image {}. \
             Upgrade the dev VM (scripts/devvm.sh upgrade) or flash the box:\n  {}",
            image.commit,
            blocked.join("\n  ")
        )
        .into());
    }
    Ok(record)
}

fn report(record: &Record, sync: Option<&Sync>) -> Result<()> {
    let summary = serde_json::json!({
        "image": record.image,
        "commit": record.commit,
        "sync": sync,
    });
    print(&summary)
}

/// The last complete sync with its commit, and the sync that stopped partway, if one did.
pub(super) fn status(record: &Record, pending: bool) -> serde_json::Value {
    let mut done = record.syncs.iter().rev();
    let interrupted = if pending { done.next() } else { None };
    serde_json::json!({
        "image": record.image,
        "commit": interrupted.map_or(&record.commit, |sync| &sync.previous_commit),
        "sync": done.next(),
        "interrupted": interrupted,
    })
}

fn print(summary: &serde_json::Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(summary)?);
    Ok(())
}
