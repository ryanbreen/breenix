//! Update a box's userland in place. The target commit's own image recipe builds
//! the root on the Mac. The files and links that differ from the box's /bin, /sbin
//! and /usr are renamed into the running root. The kernel keeps running, so a sync warns
//! when its commit changes the kernel's inputs.

use super::{checked, git, git_state, toolchain_arch, toolchain_id, BoxPaths, SyncManifest};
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
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const STATE: &str = "/var/lib/btest";
/// Beside btest's installed.json, whose readers expect one history per package.
const RECORD: &str = "userland-sync.json";
const PENDING: &str = "userland-sync.next";
/// Syncs whose replaced files stay on the box.
const KEEP: usize = 3;
const TOOLS: &str = "/bin:/usr/bin:/sbin:/usr/sbin";
const ROOTS: [&str; 3] = ["/bin", "/sbin", "/usr"];
/// Records of the image itself: its generation, inventory, and selected toolchain.
const IMAGE_RECORDS: &str = "/usr/lib/breenix";
/// A command belongs in one of these. PATH lists several, so a moved command's old copy goes.
const COMMANDS: [&str; 4] = ["/bin", "/sbin", "/usr/bin", "/usr/sbin"];
/// Images from before DEV-559 hold BusyBox: its name on PATH, and the libc suite's corpus
/// directory, where it has a hard link for each applet. A whole sync removes both.
const OLD_BUSYBOX: &str = "/bin/busybox";
const OLD_CORPUS: &str = "/usr/libexec/breenix/libc/bin";

/// What the boot image holds besides the userland: the kernel, the files it compiles
/// from outside kernel/, its linker and assembler, the x86 boot configuration, the
/// R240's boot manager, and the toolchain runtime in /lib. A test compares the list with the kernel's sources.
pub(super) const IMAGE_INPUTS: [&str; 30] = [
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
    "libs/libbreenix/src/console_ioctl.rs",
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

/// What is at a path, and the inode that holds it: hard links to one file share it.
/// On the box it is the device and inode, in the image debugfs's inode number.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(super) struct Entry {
    pub inode: String,
    #[serde(flatten)]
    pub node: Node,
}

/// Absolute path on the box to what is there.
pub(super) type Tree = BTreeMap<String, Entry>;

impl Entry {
    /// Whether this is the content that the record has. The mode and owner come later.
    fn holds(&self, other: &Entry) -> bool {
        match (&self.node, &other.node) {
            (Node::File { sha256: a, .. }, Node::File { sha256: b, .. }) => a == b,
            (Node::Dir { .. }, Node::Dir { .. }) => true,
            (a, b) => a == b,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(super) struct Change {
    pub name: String,
    pub path: String,
    pub old: Option<Entry>,
    pub new: Option<Entry>,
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
    /// The sync's own directory, with the files it replaced, is still on the box.
    pub kept: bool,
    /// That directory's device and inode. Another one at its path is someone else's.
    pub directory_inode: String,
    pub changes: Vec<Change>,
}

impl Sync {
    /// The directory that this sync creates. New files wait there until they are renamed
    /// into place, beside a hard link to each file they replace.
    pub fn directory(&self) -> String {
        format!("{STATE}/userland-sync-{}", self.time_unix_ms)
    }

    fn new_file(&self, index: usize) -> String {
        format!("{}/new-{index}", self.directory())
    }

    fn old_file(&self, index: usize) -> String {
        format!("{}/old-{index}", self.directory())
    }

    /// Where a removed file goes first, so that what is deleted is known.
    fn gone_file(&self, index: usize) -> String {
        format!("{}/gone-{index}", self.directory())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Record {
    pub image: Image,
    /// The commit the whole userland is at.
    pub commit: String,
    pub syncs: Vec<Sync>,
}

/// The paths that differ between two commits and that a sync does not send.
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
            Some(entry) => tree.insert(change.path.clone(), entry.clone()),
            None => tree.remove(&change.path),
        };
    }
    tree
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
/// A sync of one name with --only splits them, and equal bytes alone do not show it.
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

/// The differences to install. Directories are created when missing and otherwise left alone.
/// An old copy of a moved command goes only if it is still what a recorded sync put there.
/// A whole sync also removes `busybox`, the names the survey found leading to BusyBox.
pub(super) fn select(
    wanted: &Tree,
    live: &Tree,
    busybox: &BTreeSet<String>,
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
    if only.is_empty() {
        // An old image's BusyBox names, from the survey. Directories stay.
        removed.extend(
            busybox
                .iter()
                .filter(|path| !wanted.contains_key(*path))
                .cloned(),
        );
    }
    let moved = removed.into_iter().map(|path| (path, None));
    let installed = wanted
        .iter()
        .map(|(path, entry)| (path.clone(), Some(entry)));
    for (path, new) in installed.chain(moved) {
        let old = live.get(&path);
        let nodes = (old.map(|entry| &entry.node), new.map(|entry| &entry.node));
        let same = nodes.0 == nodes.1 && !split.contains(&path);
        if same || !only.is_empty() && !chosen.contains(&path) {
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
# A rename replaces a file whole only within one file system.
together() {
    first=$(stat -c %d "$1/.")
    second=$(stat -c %d "$2/.")
    [ "$first" = "$second" ] || fail "$2 is on another file system than $1"
}
identity() { stat -c '%d:%i' "$1" 2> /dev/null || :; }
changed() { fail "changed on the box during the sync: $1"; }
# Back up, replace, or remove only the file whose device and inode the record has for
# this path. With -T, the last name is taken as it is, even if it leads to a directory.
expect() { [ "$(identity "$1")" = "$2" ] || changed "$1"; }
# A hard link in the sync's own directory to the file at a path.
keep() {
    expect "$1" "$3"
    ln -PT "$1" "$2"
    [ "$(identity "$2")" = "$3" ] || { rm -f "$2"; changed "$1"; }
}
place() {
    expect "$2" "$3"
    # ln refuses a name that is taken. A directory replaces only an empty one.
    if [ -z "$3" ] && { [ -L "$1" ] || [ ! -d "$1" ]; }; then
        ln -PT "$1" "$2"
        rm -f "$1"
    else
        mv -fT "$1" "$2"
    fi
}
# The rename takes one file whole. If it is not the recorded one, it goes back.
remove() {
    expect "$1" "$2"
    mv -fT "$1" "$3"
    if [ "$(identity "$3")" != "$2" ]; then
        ln -PT "$3" "$1" || fail "$1 is now at $3"
        rm -f "$3"
        changed "$1"
    fi
    rm -f "$3"
}
# Delete one name in a sync's directory, if it still is what the last look found there.
drop() {
    [ "$(identity "$1")" = "$2" ] || return 0
    if [ -d "$1" ] && [ ! -L "$1" ]; then rmdir "$1" || :; else rm -f "$1"; fi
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

    /// Publish the record by a rename out of the sync's own directory.
    fn put_record(&self, sync: &Sync, name: &str, record: &Record) -> Result<()> {
        let mut bytes = serde_json::to_vec_pretty(record)?;
        bytes.push(b'\n');
        let mut file = tempfile::tempfile()?;
        file.write_all(&bytes)?;
        io::Seek::rewind(&mut file)?;
        let digest = format!("{:x}", Sha256::digest(&bytes));
        let stage = self.at(&format!("{}/record", sync.directory()));
        self.put(&stage, file.into(), bytes.len() as u64, &digest, 0o644)?;
        self.script(&format!(
            "mv -fT {} {}\nsync {}\n",
            quote(&stage),
            quote(&self.state(name)),
            quote(&self.at(STATE))
        ))
        .map(drop)
    }

    pub fn inventory<'p>(&self, paths: impl IntoIterator<Item = &'p String>) -> Result<Tree> {
        let body: String = paths
            .into_iter()
            .map(|path| format!("look {}\n", quote(&self.at(path))))
            .collect();
        self.listing(&body)
    }

    /// What a sync compares: the candidates, and for a whole sync an old image's BusyBox
    /// names: /bin/busybox, each name in its corpus directory, and each name in the corpus
    /// or a command directory that leads to BusyBox's file, itself or through symbolic
    /// links. Only those are read, so the survey hashes no other command. The second
    /// result is the BusyBox names, which a whole sync removes.
    pub fn survey(&self, wanted: &Tree, only: &[String]) -> Result<(Tree, BTreeSet<String>)> {
        let mut tree = self.inventory(&candidates(wanted))?;
        if !only.is_empty() {
            return Ok((tree, BTreeSet::new()));
        }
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
        let (found, boxes) = self.lines(&format!(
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
        Ok((tree, boxes))
    }

    /// The entries that `look` lines from a script describe.
    fn listing(&self, body: &str) -> Result<Tree> {
        Ok(self.lines(body)?.0)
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
        // A paired image names its own root. Its records outlast a flash of the kernel alone.
        let same = if image.root.starts_with("gen-") {
            record.image.root == image.root
        } else {
            record.image == *image
        };
        if !same {
            return Ok((fresh, false));
        }
        Ok((record, state == "pending"))
    }

    /// Put each change's `new` node in place. `files` holds the new bytes, by path.
    pub fn install(&self, mut record: Record, mut sync: Sync, files: &Path) -> Result<Record> {
        let mut changes = sync.changes.clone();
        let created: BTreeSet<_> = changes
            .iter()
            .filter(|change| change.old.is_none())
            .map(|change| change.path.as_str())
            .collect();
        let parents: BTreeSet<_> = changes
            .iter()
            .filter_map(|change| Some(change.path.rsplit_once('/')?.0))
            .filter(|parent| !created.contains(parent))
            .collect();
        let state = quote(&self.at(STATE));
        let mut claim = format!("mkdir -p {state}\n");
        for parent in parents {
            claim.push_str(&format!("together {state} {}\n", quote(&self.at(parent))));
        }
        // mkdir refuses a name that is taken, so the directory starts empty and is this sync's.
        let directory = quote(&self.at(&sync.directory()));
        claim.push_str(&format!("mkdir -m 700 {directory}\nidentity {directory}\n"));
        sync.directory_inode = String::from_utf8(self.script(&claim)?)?.trim().to_owned();
        if sync.only.is_empty() {
            record.commit = sync.commit.clone();
        }
        record.syncs.push(sync.clone());
        // Until the record is finished, a rollback undoes whatever part of the sync was done.
        self.put_record(&sync, PENDING, &record)?;

        let mut first: BTreeMap<&str, String> = BTreeMap::new();
        let mut prepare = String::new();
        let mut commit = String::new();
        for (index, change) in sync.changes.iter().enumerate() {
            let path = quote(&self.at(&change.path));
            if change.old.is_some() {
                let kept = quote(&self.at(&sync.old_file(index)));
                prepare.push_str(&format!("keep {path} {kept} {}\n", inode(&change.old)));
            }
            let Some(new) = &change.new else {
                let gone = quote(&self.at(&sync.gone_file(index)));
                commit.push_str(&format!("remove {path} {} {gone}\n", inode(&change.old)));
                continue;
            };
            let file = self.at(&sync.new_file(index));
            let stage = quote(&file);
            if let Some(source) = first.get(new.inode.as_str()) {
                // Applets are one file under many names in the image too.
                prepare.push_str(&format!("ln -PT {source} {stage}\n"));
            } else {
                match &new.node {
                    Node::File {
                        sha256,
                        size,
                        mode,
                        uid,
                        gid,
                    } => {
                        let bits = u32::from_str_radix(mode, 8)?;
                        let source = fs::File::open(files.join(&change.path[1..]))?;
                        self.put(&file, source.into(), *size, sha256, bits)?;
                        // bput publishes as root with permission bits only.
                        prepare.push_str(&format!("chown {uid}:{gid} {stage}\n"));
                        prepare.push_str(&format!("chmod {mode} {stage}\n"));
                    }
                    Node::Link { target } => {
                        prepare.push_str(&format!("ln -s {} {stage}\n", quote(target)));
                    }
                    Node::Dir { mode, uid, gid } => prepare.push_str(&format!(
                        "mkdir {stage}\nchown {uid}:{gid} {stage}\nchmod {mode} {stage}\n"
                    )),
                    Node::Other => return Err("unsupported file type".into()),
                }
                first.insert(&new.inode, stage.clone());
            }
            commit.push_str(&format!("place {stage} {path} {}\n", inode(&change.old)));
        }
        self.script(&prepare)?;

        let names: Vec<_> = (0..changes.len())
            .flat_map(|index| [sync.old_file(index), sync.new_file(index)])
            .collect();
        let staged = self.inventory(&names)?;
        for (change, names) in changes.iter_mut().zip(names.chunks(2)) {
            let new = staged.get(&names[1]);
            if staged.get(&names[0]) != change.old.as_ref()
                || new.map(|entry| &entry.node) != change.new.as_ref().map(|entry| &entry.node)
            {
                return Err(format!("{} changed while the sync was prepared", change.path).into());
            }
            change.new = new.cloned();
        }
        // The record now names the very files that the next script puts in place.
        record.syncs.last_mut().expect("this sync").changes = changes.clone();
        self.put_record(&sync, PENDING, &record)?;
        self.script(&commit)?;
        let now = self.inventory(changes.iter().map(|change| &change.path))?;
        if let Some(change) = changes.iter().find(|c| now.get(&c.path) != c.new.as_ref()) {
            return Err(format!("{} differs from what was installed", change.path).into());
        }
        let older = record.syncs.len().saturating_sub(KEEP);
        let mut dropped = Vec::new();
        for old in &mut record.syncs[..older] {
            if old.kept {
                dropped.push(old.clone());
                old.kept = false;
            }
        }
        self.finish(&sync, &record, &dropped)?;
        Ok(record)
    }

    /// Publish the record, and then clear the directories that it no longer speaks for.
    fn finish(&self, sync: &Sync, record: &Record, dropped: &[Sync]) -> Result<()> {
        self.put_record(sync, RECORD, record)?;
        self.script(&format!("rm -f {}\nsync\n", quote(&self.state(PENDING))))?;
        dropped.iter().try_for_each(|sync| self.clear(sync))
    }

    /// Delete what a sync put in its own directory, and then the directory if it is empty.
    fn clear(&self, sync: &Sync) -> Result<()> {
        let names: Vec<_> = (0..sync.changes.len())
            .flat_map(|index| {
                [
                    sync.old_file(index),
                    sync.gone_file(index),
                    sync.new_file(index),
                ]
            })
            .collect();
        let found = self.inventory(&names)?;
        let directory = quote(&self.at(&sync.directory()));
        let mut script = format!(
            "if [ \"$(identity {directory})\" = {} ]; then\n:\n",
            quote(&sync.directory_inode)
        );
        for (change, names) in sync.changes.iter().zip(names.chunks(3)) {
            for name in names {
                let Some(entry) = found.get(name) else {
                    continue;
                };
                // An interrupted sync's record may not have its new files' inodes yet.
                let arrived =
                    *name == names[2] && change.new.as_ref().is_some_and(|new| entry.holds(new));
                let mut recorded = [&change.old, &change.new].into_iter().flatten();
                if arrived || recorded.any(|known| known.inode == entry.inode) {
                    let name = quote(&self.at(name));
                    script.push_str(&format!("drop {name} {}\n", quote(&entry.inode)));
                }
            }
        }
        script.push_str(&format!(
            "rmdir {directory} || :\nfi\n[ ! -d {directory} ] || echo left\n"
        ));
        if !self.script(&script)?.is_empty() {
            eprintln!(
                "bdev: left {}, which holds something the sync did not put there",
                sync.directory()
            );
        }
        Ok(())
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
        if !sync.kept {
            return Err("the files that sync replaced are no longer kept".into());
        }
        let directory = sync.directory();
        let found = self.inventory([&directory])?;
        if found.get(&directory).map(|entry| &entry.inode) != Some(&sync.directory_inode) {
            return Err(format!(
                "{directory} is not the directory that sync made, so nothing was rolled back"
            )
            .into());
        }
        let live = self.inventory(sync.changes.iter().map(|change| &change.path))?;
        // The inode counts here: a path is as it was only when it names the same file.
        let undo: Vec<_> = sync
            .changes
            .iter()
            .enumerate()
            .filter(|(_, change)| live.get(&change.path) != change.old.as_ref())
            .collect();
        let kept = self.inventory(
            &undo
                .iter()
                .map(|(index, _)| sync.old_file(*index))
                .collect::<Vec<_>>(),
        )?;
        let differs: Vec<_> = undo
            .iter()
            .filter(|(index, change)| {
                live.get(&change.path) != change.new.as_ref()
                    || kept.get(&sync.old_file(*index)) != change.old.as_ref()
            })
            .map(|(_, change)| change.path.as_str())
            .collect();
        if !differs.is_empty() {
            return Err(format!(
                "changed on the box since the sync, so nothing was rolled back: {}",
                differs.join(", ")
            )
            .into());
        }
        let (mut commit, mut directories) = (String::new(), String::new());
        for (index, change) in undo {
            let path = quote(&self.at(&change.path));
            let installed = inode(&change.new);
            match (&change.old, change.new.as_ref().map(|entry| &entry.node)) {
                (Some(_), _) => {
                    let kept = quote(&self.at(&sync.old_file(index)));
                    commit.push_str(&format!("place {kept} {path} {installed}\n"));
                }
                // Keep a directory that something else has since used.
                (None, Some(Node::Dir { .. })) => {
                    directories.insert_str(0, &format!("rmdir {path} || :\n"));
                }
                (None, _) => {
                    let gone = quote(&self.at(&sync.gone_file(index)));
                    commit.push_str(&format!("remove {path} {installed} {gone}\n"));
                }
            }
        }
        self.script(&(commit + &directories))?;
        record.commit = sync.previous_commit.clone();
        self.finish(&sync, &record, std::slice::from_ref(&sync))?;
        Ok((record, sync))
    }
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
                let node = Node::Dir {
                    mode: bits,
                    uid,
                    gid,
                };
                let inode = inode.into();
                tree.insert(directory.clone(), Entry { inode, node });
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
            let inode = inode.into();
            tree.insert(path, Entry { inode, node });
        }
        if let Some(missing) = pending.first() {
            return Err(format!("the image has no directory {missing}").into());
        }
    }
    Ok(tree)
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

/// Read what scripts/install-layout.sh put under `root`. `owners` is its list of the owners
/// that an unprivileged build cannot set.
fn layout_tree(root: &Path, owners: &str) -> Result<Tree> {
    let owners: BTreeMap<&Path, &str> = owners
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(owner, path)| (Path::new(path), owner))
        .collect();
    let mut tree = Tree::new();
    let mut pending: Vec<_> = ROOTS.map(|path| root.join(&path[1..])).into();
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
            let bytes = fs::read(&file)?;
            Node::File {
                sha256: format!("{:x}", Sha256::digest(&bytes)),
                size: bytes.len() as u64,
                mode,
                uid,
                gid,
            }
        };
        let inode = metadata.ino().to_string();
        tree.insert(path, Entry { inode, node });
    }
    Ok(tree)
}

/// Run one step of a build at nice 15, in `source` and without the network.
fn step(source: &Path, path: &OsString, owners: Option<&str>, words: &[&str]) -> Result<()> {
    eprintln!("bdev: {}", words.join(" "));
    let status = Command::new("/usr/bin/nice")
        .args(["-n", "15", "/bin/sh", "-c", "umask 022; exec \"$@\"", "sh"])
        .arg(source.join(words[0]))
        .args(&words[1..])
        .current_dir(source)
        .env("PATH", path)
        .env("CARGO_NET_OFFLINE", "true")
        .env("CARGO_BUILD_JOBS", "8")
        .env("BREENIX_REPRODUCIBLE_EXT2", "1")
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET_DIR")
        .env_remove("BREENIX_RUST_FORK_LIBRARY")
        .envs(owners.map(|owners| ("BREENIX_EXT2_OWNERS", owners)))
        .stdin(Stdio::null())
        .stdout(io::stderr())
        .status()?;
    if !status.success() {
        return Err(format!("{} failed ({status})", words.join(" ")).into());
    }
    Ok(())
}

/// Lay out the programs in `programs` under `root`, and list their owners in `owners`.
pub(super) fn lay_out(source: &Path, root: &str, programs: &str, owners: &str) -> Result<Tree> {
    fs::create_dir_all(Path::new(root).join("etc/breenix"))?;
    // The script is not executable.
    let script = ["/bin/sh", "scripts/install-layout.sh"];
    let table = "libs/libbreenix/src/layout.tsv";
    let words = [&script[..], &[root, programs, table]].concat();
    step(source, &search_path(), Some(owners), &words)?;
    layout_tree(Path::new(root), &fs::read_to_string(owners)?)
}

/// Build the userland as the image does, without the kernel or network. With named commands,
/// build and lay out only their programs.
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
    // The target commit has its own recipe, and an older one has no named builds.
    let named = !only.is_empty() && source.join("userspace/programs/build_plan.py").exists();
    let mut recipe = vec![
        vec!["scripts/rust-fork.sh", "sync"],
        vec!["userspace/programs/build.sh", "--arch", arch],
    ];
    if named {
        recipe[1].extend(only.iter().flat_map(|name| ["-p", name.as_str()]));
        recipe[1].extend(["--stage", &programs]);
    } else {
        recipe.push(vec!["scripts/create_ext2_disk.sh", "--arch", arch]);
    }
    let state = git_state(source)?;
    for words in recipe {
        step(source, &path, None, &words)?;
    }
    let laid_out = named
        .then(|| lay_out(source, &root, &programs, &owners))
        .transpose()?;
    // Cargo rewrites a stale lock file, so a clean tree also shows that the locks held.
    if !git_state(source)?.same_checkout(&state) {
        return Err("the build changed its sources".into());
    }
    if let Some(tree) = laid_out {
        // The changes name files under this directory.
        for directory in ROOTS {
            fs::rename(
                format!("{root}{directory}"),
                files.path().join(&directory[1..]),
            )?;
        }
        return Ok((files, tree));
    }
    let image = source.join(if arch == "aarch64" {
        "target/ext2-aarch64.img"
    } else {
        "target/ext2.img"
    });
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
        ready(live, &image)?;
        // An old kernel does not name its commit.
        let kernel = kernel_commit(live.remote)
            .ok()
            .filter(|name| is_commit(name));
        let kernel = kernel.unwrap_or(image.commit);
        if let Some(warning) = kernel_warning(repo, &kernel, &commit) {
            eprintln!("bdev: warning: {warning}");
        }
        let current = live
            .remote
            .run(&["/bin/cat", &format!("{TOOLCHAIN}/CURRENT")])?;
        arch = toolchain_arch(toolchain_id(&String::from_utf8(current)?)?).to_owned();
        Ok(())
    })?;
    if arch == "x86_64" && only.is_empty() && env::var_os("BREENIX_E6_DEVBOX").is_none() {
        return Err("an x86 box needs BREENIX_E6_DEVBOX, as its image build does".into());
    }
    let source = cache.join("source");
    checkout(repo, &source, &commit)?;
    let (files, wanted) = build(&source, &arch, &only)?;

    on_box(&mut |live, image| {
        // The box was free for other work during the build.
        let record = ready(live, &image)?;
        let (found, busybox) = live.survey(&wanted, &only)?;
        let changes = select(&wanted, &found, &busybox, &only, &placed(&record))?;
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
        let sync = Sync {
            commit: commit.clone(),
            previous_commit: record.commit.clone(),
            time_unix_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)?
                .as_millis()
                .try_into()?,
            only: only.clone(),
            kept: true,
            directory_inode: String::new(),
            changes,
        };
        let record = send_and_install(live, &image, &source, record, sync, files.path())?;
        report(&record, record.syncs.last())
    })
}

/// Send the source tree, then install the built files, so the source goes up
/// through the SFTP server that the box has before this sync replaces a program.
pub(super) fn send_and_install(
    live: &Live<'_>,
    image: &Image,
    source: &Path,
    record: Record,
    sync: Sync,
    files: &Path,
) -> Result<Record> {
    let manifest = SyncManifest::load()?;
    let layout = manifest.layout(source)?;
    super::sync(
        source,
        live.remote,
        true,
        &manifest,
        &layout.roots,
        git_state(source)?,
    )?;
    live.install(record, sync.clone(), files)
        .map_err(|error| format!("{error}\n{}", live.advice(image, &sync)).into())
}

/// The box's record, once its last sync is whole.
fn ready(live: &Live<'_>, image: &Image) -> Result<Record> {
    let (record, pending) = live.record(image)?;
    if pending {
        return Err("the last sync stopped partway; undo it with sync-userland --rollback".into());
    }
    Ok(record)
}

/// Names what a sync to this commit leaves as the running kernel's commit has it.
pub(super) fn kernel_warning(repo: &Path, kernel: &str, commit: &str) -> Option<String> {
    match image_changes(repo, kernel, commit) {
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
