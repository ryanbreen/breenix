use super::userland::*;
use super::{git, BoxPaths, TOOLCHAIN};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

struct CatImage {
    tree: Tree,
    cat: Vec<u8>,
}

static CAT_IMAGES: std::sync::LazyLock<[CatImage; 2]> = std::sync::LazyLock::new(|| {
    let scratch = tempfile::tempdir().unwrap();
    let status = std::process::Command::new("bash")
        .env("PATH", search_path())
        .arg("tests/build-cat-images.sh")
        .arg(scratch.path())
        .status()
        .unwrap();
    assert!(status.success());
    ["image", "sync-cache"].map(|lane| {
        let root = scratch.path().join(lane);
        CatImage {
            tree: layout_tree(&root, b"").unwrap(),
            cat: fs::read(root.join("bin/cat")).unwrap(),
        }
    })
});

#[test]
fn same_commit_cat_bytes_match() {
    let [image, sync] = &*CAT_IMAGES;
    assert!(!image.cat.is_empty());
    assert!(
        image.cat == sync.cat,
        "/bin/cat differs: {:?} vs {:?}",
        image.tree["/bin/cat"].node,
        sync.tree["/bin/cat"].node
    );
}

#[test]
fn same_commit_sync_plan_is_empty() {
    let [image, sync] = &*CAT_IMAGES;
    assert_eq!(
        select(&sync.tree, &image.tree, &BTreeSet::new(), &[], &Tree::new()).unwrap(),
        []
    );
}

fn commit(repo: &Path, files: &[(&str, &str)]) -> String {
    for (path, text) in files {
        let path = repo.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    git(repo, &["add", "."]).unwrap();
    let words = "-c user.name=Fixture -c user.email=fixture@example.invalid commit -qm change";
    git(repo, &words.split(' ').collect::<Vec<_>>()).unwrap();
    String::from_utf8(git(repo, &["rev-parse", "HEAD"]).unwrap())
        .unwrap()
        .trim()
        .into()
}

#[test]
fn a_kernel_input_is_named_and_a_userland_change_is_not() {
    let files = tempfile::tempdir().unwrap();
    let repo = files.path();
    git(repo, &["init", "-q"]).unwrap();
    let manifest = "[profile.release]\nopt-level = 3\n\n[[test]]\nname = \"one\"\n";
    let base = commit(
        repo,
        &[
            ("Cargo.toml", manifest),
            ("kernel/src/main.rs", "old"),
            ("libs/libbreenix/src/kd.rs", "old"),
            ("libs/gpu-abi/Cargo.toml", "[features]\nalloc = []\n"),
            ("userland/cat/src/main.rs", "old"),
        ],
    );
    let userland = commit(
        repo,
        &[
            (
                "Cargo.toml",
                &format!("{manifest}\n[[test]]\nname = \"two\"\n"),
            ),
            ("libs/libbreenix/src/layout.tsv", "new"),
            // The library can now be built by itself. The kernel gets the same crate.
            (
                "libs/gpu-abi/Cargo.toml",
                "[features]\nalloc = []\n\n# Alone.\n[workspace]\n",
            ),
            ("libs/gpu-abi/Cargo.lock", "version = 4\n"),
            ("userland/cat/src/main.rs", "new"),
            ("userspace/programs/src/init.rs", "new"),
            // A neighbour whose name starts like an input's.
            ("kernel-notes.md", "new"),
        ],
    );
    assert_eq!(image_changes(repo, &base, &userland, None).unwrap(), [""; 0]);
    let kernel = commit(
        repo,
        &[
            ("Cargo.toml", "[profile.release]\nopt-level = 2\n"),
            ("kernel/src/main.rs", "new"),
            ("libs/libbreenix/src/kd.rs", "new"),
            ("libs/gpu-abi/Cargo.toml", "[features]\nalloc = [\"x\"]\n"),
            // The boot image's framebuffer size, and the serial lines the kernel keeps whole.
            ("build.rs", "1600"),
            ("docs/boot-path.json", "{}"),
        ],
    );
    let expected = [
        "build.rs",
        "docs/boot-path.json",
        "kernel/src/main.rs",
        "libs/gpu-abi/Cargo.toml",
        "libs/libbreenix/src/kd.rs",
        "Cargo.toml",
    ];
    assert_eq!(image_changes(repo, &base, &kernel, None).unwrap(), expected);
    // A box already past the kernel change can go back to neither side of it.
    assert_eq!(image_changes(repo, &kernel, &base, None).unwrap(), expected);

    // The sync goes on in each case.
    assert_eq!(kernel_warning(repo, &base, &userland, None), None);
    let warning = kernel_warning(repo, &base, &kernel, None).unwrap();
    assert!(warning.contains("kernel/src/main.rs"), "{warning}");
    let unknown = kernel_warning(repo, &"0".repeat(40), &kernel, None).unwrap();
    assert!(unknown.starts_with("cannot compare"), "{unknown}");
}

#[test]
fn the_kernel_differs_when_what_it_takes_of_breengel_does() {
    let files = tempfile::tempdir().unwrap();
    let repo = files.path();
    let breengel = repo.join("build/breengel");
    fs::create_dir_all(&breengel).unwrap();
    for folder in [repo, &breengel] {
        git(folder, &["init", "-q"]).unwrap();
    }
    fs::write(repo.join(".gitignore"), "build\n").unwrap();
    let old = commit(&breengel, &[("crates/stream/src/draw.rs", "old"), ("crates/libgfx/src/lib.rs", "old")]);
    let picture = commit(&breengel, &[("crates/libgfx/src/lib.rs", "new"), ("crates/stream/tests/a.rs", "new")]);
    let check = commit(&breengel, &[("crates/stream/src/draw.rs", "new")]);
    let pin = |name: &str| commit(repo, &[("breengel.toml", &format!("# Why.\ncommit = \"{name}\"\n"))]);
    let (base, libraries, validator, unknown) = (pin(&old), pin(&picture), pin(&check), pin(&"0".repeat(40)));
    let changes = |to: &str, with: Option<&str>| image_changes(repo, &base, to, with).unwrap();
    assert_eq!(changes(&libraries, None), [""; 0]);
    assert_eq!(changes(&validator, None), ["breengel/crates/stream/src/draw.rs"]);
    // The BreenGL that was asked for counts, and not the pin.
    assert_eq!(changes(&base, Some(&check)), ["breengel/crates/stream/src/draw.rs"]);
    assert_eq!(changes(&validator, Some(&picture)), [""; 0]);
    assert_eq!(changes(&unknown, None), ["breengel.toml"]);
}

#[test]
fn a_cloud_machine_keeps_its_syncs_under_a_kernel_written_alone() {
    let fixture = Fixture::new();
    let wanted = before(&fixture);
    let on = |commit: &str| Image { root: "none".into(), ..image(commit) };
    fixture.with(|live| {
        let cloud = Live { vm: false, cloud: true, ..*live };
        let (record, _) = cloud.record(&on("base")).unwrap();
        let found = cloud.inventory(&candidates(&wanted)).unwrap();
        let only = ["cat".to_owned()];
        let changes = select(&wanted, &found, &BTreeSet::new(), &only, &Tree::new()).unwrap();
        let sync = sync("target", "base", &["cat"], changes);
        cloud.install(record, sync, &fixture.path("built"), BTreeMap::new()).unwrap();
        assert_eq!(cloud.record(&on("kernel")).unwrap().0.syncs.len(), 1);
        // On another box a new kernel with no paired root came with a new system.
        assert_eq!(live.record(&on("kernel")).unwrap().0.syncs.len(), 0);
    });
}

#[test]
fn a_kernel_flash_keeps_the_syncs_of_the_same_root() {
    let fixture = Fixture::new();
    let wanted = before(&fixture);
    let on = |commit: &str, root: &str| Image {
        root: root.into(),
        ..image(commit)
    };
    fixture.with(|live| {
        let (record, _) = live.record(&on("base", "gen-a")).unwrap();
        let found = live.inventory(&candidates(&wanted)).unwrap();
        let only = ["cat".to_owned()];
        let changes = select(&wanted, &found, &BTreeSet::new(), &only, &Tree::new()).unwrap();
        let sync = sync("target", "base", &["cat"], changes);
        live.install(record, sync, &fixture.path("built"), BTreeMap::new())
            .unwrap();
        let (record, _) = live.record(&on("kernel", "gen-a")).unwrap();
        assert_eq!(
            (record.commit.as_deref(), record.syncs.len()),
            (Some("base"), 1)
        );
        let (record, _) = live.record(&on("kernel", "gen-b")).unwrap();
        assert_eq!(
            (record.commit.as_deref(), record.syncs.len()),
            (Some("kernel"), 0)
        );
        // Without a VM's record, the commit is the kernel's, and the image names the programs'.
        let flashed = Live { vm: false, ..*live };
        let commit = || flashed.record(&on("kernel", "gen-b")).unwrap().0.commit;
        assert_eq!(commit(), None);
        fs::create_dir_all(fixture.path("box/usr/lib/breenix")).unwrap();
        fixture.installed("usr/lib/breenix/userland.json", r#"{"commit": "programs"}"#);
        assert_eq!(commit().as_deref(), Some("programs"));
    });
}

#[test]
fn image_inputs_cover_what_the_kernel_reads_outside_its_directory() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let names = git(
        &repo,
        &["ls-files", "-z", "kernel", "libs/screen-capture/Cargo.toml"],
    )
    .unwrap();
    let mut found = BTreeSet::new();
    for name in String::from_utf8(names).unwrap().split_terminator('\0') {
        if !name.ends_with(".rs") && !name.ends_with("Cargo.toml") {
            continue;
        }
        let text = fs::read_to_string(repo.join(name)).unwrap();
        // Attributes, include macros, and Cargo dependencies quote the path.
        for quoted in text
            .split('"')
            .filter(|part| part.starts_with("../") && !part.contains('\n'))
        {
            let mut path = Path::new(name).parent().unwrap().to_path_buf();
            for part in Path::new(quoted).components() {
                match part.as_os_str().to_str().unwrap() {
                    ".." => assert!(path.pop()),
                    part => path.push(part),
                }
            }
            // The kernel's host tests read tests/ and the host-test crates.
            let host_test = path.starts_with("tests")
                || path
                    .iter()
                    .any(|part| part.to_str().unwrap().ends_with("-host-tests"));
            if repo.join(&path).exists() && !path.starts_with("kernel") && !host_test {
                found.insert(path);
            }
        }
        // The build script names the files it compiles in from the repository's root.
        if ["kernel/build.rs", "kernel/stage_markers.rs"].contains(&name) {
            for quoted in text.split('"').filter(|part| part.contains('/')) {
                for arch in ["aarch64", "x86_64"] {
                    let path = PathBuf::from(quoted.replace("{arch}", arch));
                    if path.is_relative() && repo.join(&path).is_file() {
                        found.insert(path);
                    }
                }
            }
        }
    }
    for known in [
        "libs/libbreenix/src/kd.rs",
        "docs/metal/boot-path.json",
        "tools/breenix-runs/Sources/BreenixRuns/Resources/boot-stages-aarch64.json",
    ] {
        assert!(found.contains(Path::new(known)), "{known}: {found:?}");
    }
    // The build script asks lanes.py which BreenGL this is, and compiles in neither. Of BreenGL, image_changes compares
    // what the kernel takes by the two commits' pins (the_kernel_differs_when_what_it_takes_of_breengel_does).
    let asked = ["breengel", "breengel/breenix", "breengel/crates", "breengel.toml", "scripts/lanes.py"];
    let missing: Vec<_> = found
        .iter()
        .filter(|path| !asked.iter().any(|name| path.as_path() == Path::new(name)))
        .filter(|path| !IMAGE_INPUTS.iter().any(|input| path.starts_with(input)))
        .collect();
    assert!(missing.is_empty(), "add to IMAGE_INPUTS: {missing:?}");
    for input in IMAGE_INPUTS {
        assert!(repo.join(input).exists(), "{input} is gone");
    }
}

#[test]
fn a_box_without_a_vm_record_reports_its_kernel_in_proc_version() {
    let files = tempfile::tempdir().unwrap();
    let ssh = files.path().join("ssh");
    fs::write(
        &ssh,
        "#!/bin/sh\nfor request do :; done\ncase $request in\n\
         */proc/version*) cat \"$0.version\" ;;\n\
         */proc/mounts*) echo 'gen-b / breenfs rw 0 0' ;;\n\
         *) exit 1 ;;\nesac\n",
    )
    .unwrap();
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).unwrap();
    let remote = BoxPaths {
        host: "devbox",
        source: "/unused/source",
        cache: "/unused/cache",
        ssh_program: &ssh,
        ssh_args: &[],
    };
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let version = ssh.with_extension("version");
    let prefix = "Breenix version 6.12.0-breenix (kernel) (rustc nightly) #1";
    for suffix in ["", "-dirty"] {
        fs::write(&version, format!("{prefix} commit={commit}{suffix}\n")).unwrap();
        let image = booted_image(&remote, None).unwrap();
        assert_eq!(image.commit, commit);
        assert_eq!(image.root, "gen-b");
    }
    for field in ["", " commit=unknown", " commit=1234", " commit=HEAD"] {
        fs::write(&version, format!("{prefix}{field}\n")).unwrap();
        assert!(booted_image(&remote, None).is_err(), "{field}");
    }
}

#[test]
fn a_box_that_cannot_name_its_running_kernel_is_refused() {
    let files = tempfile::tempdir().unwrap();
    // After a kernel-only flash, the inventory still names the older userland's commit.
    let ssh = files.path().join("ssh");
    let commit = "8d40755d5939".repeat(4)[..40].to_owned();
    fs::write(
        &ssh,
        format!(
            "#!/bin/sh\nfor request do :; done\ncase $request in\n\
             */proc/mounts*) echo 'gen-a / breenfs rw 0 0' ;;\n\
             *) echo '{{\"commit\": \"{commit}\"}}' ;;\nesac\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).unwrap();
    let remote = BoxPaths {
        host: "devbox",
        source: "/unused/source",
        cache: "/unused/cache",
        ssh_program: &ssh,
        ssh_args: &[],
    };
    let error = booted_image(&remote, None).unwrap_err().to_string();
    assert!(error.contains("running kernel"), "{error}");
    // The development VM's host records the commit of the run that it boots.
    let record = files.path().join("source-commit");
    fs::write(&record, format!("{commit}\n")).unwrap();
    assert_eq!(
        booted_image(&remote, Some(&record)).unwrap(),
        Image {
            commit,
            root: "gen-a".into()
        }
    );
}

/// A directory that stands in for a box's /, with the box's commands it needs.
struct Fixture {
    files: tempfile::TempDir,
    uid: u32,
    gid: u32,
}

impl Fixture {
    fn new() -> Self {
        // The box's / has no link above it, as the Mac's own folder for temporary files has.
        let real = std::env::temp_dir().canonicalize().unwrap();
        let files = tempfile::tempdir_in(real).unwrap();
        let path = |name: &str| files.path().join(name);
        for directory in [
            "box/bin",
            "box/sbin",
            "box/usr/bin",
            "box/usr/lib",
            "box/usr/sbin",
            "box/var/lib/btest",
            "tools",
        ] {
            fs::create_dir_all(path(directory)).unwrap();
        }
        let tool = |name: &str, text: &str| {
            fs::write(path(name), format!("#!/bin/sh\nset -eu\n{text}\n")).unwrap();
            fs::set_permissions(path(name), fs::Permissions::from_mode(0o755)).unwrap();
        };
        // Breenix's bput checks stdin, or with --adopt a staged file, against the size and
        // digest, then renames it into place.
        tool(
            "tools/bput",
            "if [ \"$1\" = --adopt ]; then part=$2; shift 2; else part=$1.part; cat > \"$part\"; fi\n\
            [ \"$(wc -c < \"$part\" | tr -d ' ')\" = \"$2\" ]\n\
            [ \"$(shasum -a 256 < \"$part\" | cut -d' ' -f1)\" = \"$3\" ]\n\
            chmod \"$4\" \"$part\"\nmv -f \"$part\" \"$1\"",
        );
        tool("tools/sha256sum", "exec shasum -a 256 \"$@\"");
        tool("tools/sync", ":");
        tool("tools/grep", "exec /usr/bin/grep \"$@\"");
        // Breenix's -T takes the last name as it is. macOS has only -h, which still enters
        // a directory that is not behind a link.
        for (name, flags) in [("mv", "-f"), ("ln", "-P")] {
            tool(
                &format!("tools/{name}"),
                &format!(
                    "if [ \"$1\" = {flags}T ]; then\n\
                    [ -L \"$3\" ] || [ ! -d \"$3\" ] || exit 1\n\
                    [ {name} != mv ] || [ ! -L \"$2\" ] || [ ! \"$2\" -ef \"$3\" ] || exit 1\n\
                    shift\nset -- {flags} -h \"$@\"\nfi\nexec /bin/{name} \"$@\""
                ),
            );
        }
        // macOS has no --no-copy.
        let mv = path("tools/mv");
        let works = fs::read_to_string(&mv).unwrap();
        let rename = "if [ \"$1 $2\" = '-nT --no-copy' ]; then\n\
            [ ! -L \"$4\" ] && [ ! -e \"$4\" ] || exit 1\n\
            [ \"$(/usr/bin/stat -f %d \"$3\")\" = \"$(/usr/bin/stat -f %d \"${4%/*}\")\" ] || exit 1\n\
            exec /bin/mv -n \"$3\" \"$4\"\nfi\n";
        fs::write(mv, works.replacen("set -eu\n", &format!("set -eu\n{rename}"), 1)).unwrap();
        tool("tools/rm", "exec /bin/rm \"$@\"");
        // The first Breenix tar refuses this option, and a box can still have it.
        tool(
            "tools/tar",
            "case \" $* \" in *' --same-owner '*) exit 1 ;; esac\nexec /usr/bin/tar \"$@\"",
        );
        // -L, which the box's survey uses, follows symbolic links as Breenix's does. %m, the mount
        // of a folder, is found by devices, up to what stands in for /.
        tool(
            "tools/stat",
            &format!("if [ \"$1 $2\" = '-c %m' ]; then\ncd -P \"$3\"\n\
            while [ \"$PWD\" != '{}' ] && [ \"$(/usr/bin/stat -f %d .)\" = \"$(/usr/bin/stat -f %d ..)\" ]; do cd ..; done\n\
            exec pwd\nfi\n\
            follow=\nif [ \"$1\" = -L ]; then follow=-L; shift; fi\n\
            format=$(printf '%s' \"$2\" | sed 's/%f/%Xp/; s/%a/%Mp%Lp/; s/%s/%z/; s/%n/%N/')\n\
            shift 2\n\
            /usr/bin/stat $follow -f \"$format\" \"$@\" | sed 's/ 0\\([0-7]\\)/ \\1/'", path("box").display()),
        );
        // bsync's scripts name the box's programs by absolute path. The stand-in box keeps
        // its servers under box/ and Breenix's own tools in tools/.
        tool("ssh", &format!(
            "for request do :; done\nPATH={}:/usr/bin:/bin\nexport PATH\nrequest=${{request#\"/usr/bin/sudo '-n' \"}}\n\
             case $request in\n\
             \"'/bin/bput'\"*) request=\"bput ${{request#\"'/bin/bput'\"}}\" ;;\n\
             \"'/bin/tar'\"*) request=\"tar ${{request#\"'/bin/tar'\"}}\" ;;\n\
             \"/bin/bput \"*) request=\"bput ${{request#/bin/bput}}\" ;;\n\
             \"/bin/sh -c \"*) request=$(printf '%s\\n' \"$request\" | \
             sed 's#/bin/bput #bput #g; s#/bin/sha256sum#sha256sum#g; s#/usr/sbin/#{}/usr/sbin/#g') ;;\n\
             esac\n\
             exec /bin/sh -c \"$request\"",
            path("tools").display(),
            path("box").display()
        ));
        let metadata = files.path().metadata().unwrap();
        Self {
            uid: metadata.uid(),
            gid: metadata.gid(),
            files,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.files.path().join(name)
    }

    fn with<T>(&self, action: impl FnOnce(&Live<'_>) -> T) -> T {
        // bsync enters the source tree without following links, so it gets the real path.
        let source = self.files.path().canonicalize().unwrap().join("box/src");
        let remote = BoxPaths {
            host: "user@devbox",
            source: source.to_str().unwrap(),
            cache: "/unused/cache",
            ssh_program: &self.path("ssh"),
            ssh_args: &[],
        };
        let tools = format!("{}:/usr/bin:/bin:/usr/sbin", self.path("tools").display());
        action(&Live {
            remote: &remote,
            root: self.path("box").to_str().unwrap(),
            tools: &tools,
            vm: true,
            cloud: false,
        })
    }

    fn installed(&self, path: &str, text: &str) {
        fs::write(self.path("box").join(path), text).unwrap();
        fs::set_permissions(
            self.path("box").join(path),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }

    /// A new file for the sync to send.
    fn built(&self, path: &str, text: &str, mode: &str) -> (String, Entry) {
        let file = self.path("built").join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
        let node = Node::File {
            sha256: format!("{:x}", Sha256::digest(text)),
            size: text.len() as u64,
            mode: mode.into(),
            uid: self.uid,
            gid: self.gid,
        };
        (format!("/{path}"), entry(path, node))
    }

    /// Each installed path with its mode and text or link target.
    fn contents(&self) -> Vec<String> {
        fn walk(root: &Path, directory: &Path, rows: &mut Vec<String>) {
            for entry in fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                let name = path.strip_prefix(root).unwrap().display().to_string();
                let kind = path.symlink_metadata().unwrap();
                if kind.is_symlink() {
                    rows.push(format!(
                        "{name} -> {}",
                        fs::read_link(&path).unwrap().display()
                    ));
                } else if kind.is_dir() {
                    rows.push(format!("{name}/"));
                    walk(root, &path, rows);
                } else {
                    rows.push(format!(
                        "{name} {:o} {}",
                        kind.mode() & 0o7777,
                        fs::read_to_string(&path).unwrap()
                    ));
                }
            }
        }
        let root = self.path("box");
        let mut rows = Vec::new();
        for name in ["bin", "sbin", "usr"] {
            walk(&root, &root.join(name), &mut rows);
        }
        rows.sort();
        rows
    }

    fn inode(&self, path: &str) -> u64 {
        self.path("box").join(path).metadata().unwrap().ino()
    }

    /// Have the box's `tool` run `text` before its own work. Returns what it was before.
    fn first(&self, tool: &str, text: &str) -> String {
        let tool = self.path("tools").join(tool);
        let works = fs::read_to_string(&tool).unwrap();
        fs::write(&tool, works.replacen('\n', &format!("\n{text}\n"), 1)).unwrap();
        works
    }

    /// Run `text` once, between the box's last check of `path` and its next change there.
    fn once_before(&self, path: &str, text: &str) {
        let (path, ran) = (self.path("box").join(path), self.path("ran"));
        // What retires a file names it from its folder.
        let name = path.file_name().unwrap().to_str().unwrap();
        for tool in ["ln", "mv", "rm"] {
            self.first(
                tool,
                &format!(
                    "case \" $* \" in *' {} '*|*' ./{name} '*) if mkdir '{}' 2> /dev/null; then {text}; fi ;; esac",
                    path.display(),
                    ran.display()
                ),
            );
        }
    }

    fn record(&self) -> libjson::Value {
        let path = self.path("box/var/lib/btest/userland-sync.json");
        libjson::from_slice(&fs::read(path).unwrap()).unwrap()
    }
}

fn entry(inode: &str, node: Node) -> Entry {
    Entry {
        inode: inode.into(),
        node,
    }
}

fn link(target: &str) -> Entry {
    entry(
        &format!("link to {target}"),
        Node::Link {
            target: target.into(),
        },
    )
}

fn image(commit: &str) -> Image {
    Image {
        commit: commit.into(),
        root: "volume".into(),
    }
}

fn sync(commit: &str, previous: &str, only: &[&str], changes: Vec<Change>) -> Sync {
    Sync {
        commit: commit.into(),
        previous_commit: Some(previous.into()),
        time_unix_ms: 1,
        wonderland: "wonder".into(),
        guskit: Some("kit".into()),
        breengel: Some("gl".into()),
        only: only.iter().map(|name| name.to_string()).collect(),
        changes,
    }
}

fn before(fixture: &Fixture) -> Tree {
    fixture.installed("bin/cat", "old cat");
    fixture.installed("bin/yes", "same yes");
    fixture.installed("bin/ash", "old box");
    fs::hard_link(fixture.path("box/bin/ash"), fixture.path("box/bin/sh")).unwrap();
    fixture.installed("usr/bin/tar", "moved tar");
    fixture.installed("usr/bin/mine", "installed by hand");
    symlink("../bin/cat", fixture.path("box/sbin/cat")).unwrap();
    let directory = |path: &str, mode: &str| {
        let node = Node::Dir {
            mode: mode.into(),
            uid: fixture.uid,
            gid: fixture.gid,
        };
        (path.to_owned(), entry(path, node))
    };
    // The image holds its box as one file too.
    let mut sh = fixture.built("bin/sh", "new box", "755");
    sh.1.inode = "bin/ash".into();
    Tree::from([
        // A directory's mode belongs to the box once it exists.
        directory("/bin", "700"),
        directory("/usr/bu", "755"),
        fixture.built("bin/cat", "new cat", "755"),
        fixture.built("bin/yes", "same yes", "755"),
        fixture.built("bin/ash", "new box", "755"),
        sh,
        fixture.built("bin/tar", "moved tar", "755"),
        fixture.built("bin/[", "bracket", "755"),
        fixture.built("usr/bin/su", "su", "4755"),
        ("/sbin/cat".into(), link("../bin/tar")),
        ("/usr/bu/cat".into(), link("bu")),
    ])
}

/// What an earlier sync put on the fixture: the tar that the target commit moves.
fn tar(fixture: &Fixture) -> Tree {
    fixture.with(|live| live.inventory(&["/usr/bin/tar".to_owned()]).unwrap())
}

#[test]
fn a_sync_installs_changed_bytes_and_records_them() {
    let fixture = Fixture::new();
    let wanted = before(&fixture);
    let earlier = tar(&fixture);
    // A running command keeps its inode, so the replacement must be a rename.
    let running = fs::File::open(fixture.path("box/bin/cat")).unwrap();
    fixture.with(|live| {
        let look = || live.inventory(&candidates(&wanted)).unwrap();
        let changes = select(&wanted, &look(), &BTreeSet::new(), &[], &earlier).unwrap();
        let paths: BTreeSet<_> = changes.iter().map(|change| change.path.as_str()).collect();
        assert_eq!(
            paths,
            BTreeSet::from([
                "/bin/[",
                "/bin/ash",
                "/bin/cat",
                "/bin/sh",
                "/bin/tar",
                "/sbin/cat",
                "/usr/bin/su",
                "/usr/bin/tar",
                "/usr/bu",
                "/usr/bu/cat",
            ])
        );

        let (record, pending) = live.record(&image("base")).unwrap();
        assert!(!pending && record.commit.as_deref() == Some("base"));
        // A directory that is already there is someone else's.
        let next = sync("next", "base", &[], changes.clone());
        let taken = fixture.path("box").join(&next.directory()[1..]);
        fs::create_dir(&taken).unwrap();
        fs::write(taken.join("old-0"), "theirs").unwrap();
        live.install(
            record.clone(),
            next,
            &fixture.path("built"),
            BTreeMap::new(),
        )
        .unwrap_err();
        assert_eq!(fs::read_to_string(taken.join("old-0")).unwrap(), "theirs");
        assert!(!live.record(&image("base")).unwrap().1);
        fs::remove_dir_all(&taken).unwrap();
        live.install(
            record,
            sync("next", "base", &[], changes),
            &fixture.path("built"),
            BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(
            fixture.contents(),
            [
                "bin/[ 755 bracket",
                "bin/ash 755 new box",
                "bin/cat 755 new cat",
                "bin/sh 755 new box",
                "bin/tar 755 moved tar",
                "bin/yes 755 same yes",
                "sbin/cat -> ../bin/tar",
                "usr/bin/",
                "usr/bin/mine 755 installed by hand",
                "usr/bin/su 4755 su",
                "usr/bu/",
                "usr/bu/cat -> bu",
                "usr/lib/",
                "usr/sbin/",
            ]
        );
        assert_eq!(std::io::read_to_string(&running).unwrap(), "old cat");
        // Applets are one file under many names, as in the image.
        assert_eq!(fixture.inode("bin/ash"), fixture.inode("bin/sh"));

        let json = fixture.record();
        assert_eq!(json["commit"], "next");
        assert_eq!(json["image"]["commit"], "base");
        let cat = json["syncs"][0]["changes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|change| change["path"] == "/bin/cat")
            .unwrap();
        assert_eq!(json["syncs"][0]["commit"], "next");
        assert_eq!(cat["name"], "cat");
        assert_eq!(
            cat["old"]["sha256"],
            format!("{:x}", Sha256::digest("old cat"))
        );
        assert_eq!(
            cat["new"]["sha256"],
            format!("{:x}", Sha256::digest("new cat"))
        );

        let placed = placed(&live.record(&image("base")).unwrap().0, &look());
        assert_eq!(placed.get("/bin/cat"), look().get("/bin/cat"));
        assert_eq!(placed.get("/usr/bin/tar"), None);
        // The same commit again selects no change, and another image starts afresh.
        assert_eq!(
            select(&wanted, &look(), &BTreeSet::new(), &[], &earlier).unwrap(),
            []
        );
        let commit = |name: &str| live.record(&image(name)).unwrap().0.commit;
        assert_eq!(commit("base").as_deref(), Some("next"));
        assert_eq!(commit("flashed").as_deref(), Some("flashed"));
        // An image names the Wonderland commit of its own programs.
        assert_eq!(live.record(&image("flashed")).unwrap().0.wonderland, None);
        fs::create_dir_all(fixture.path("box/usr/lib/breenix")).unwrap();
        fixture.installed(
            "usr/lib/breenix/userspace-generation.json",
            r#"{"wonderland": "w"}"#,
        );
        let flashed = live.record(&image("flashed")).unwrap().0;
        assert_eq!(flashed.wonderland.as_deref(), Some("w"));
    });
}

#[test]
fn one_command_can_be_synced_without_moving_the_boxs_commit() {
    let fixture = Fixture::new();
    let wanted = before(&fixture);
    fixture.with(|live| {
        let found = live.inventory(&candidates(&wanted)).unwrap();
        let changes = select(
            &wanted,
            &found,
            &BTreeSet::new(),
            &["tar".into()],
            &tar(&fixture),
        )
        .unwrap();
        // /sbin/cat is another name of the new tar.
        assert_eq!(
            changes.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(),
            ["/bin/tar", "/sbin/cat", "/usr/bin/tar"]
        );
        // /usr/bu is not on the box, so its cat link waits for a whole sync.
        let cat = select(
            &wanted,
            &found,
            &BTreeSet::new(),
            &["cat".into()],
            &tar(&fixture),
        )
        .unwrap();
        assert_eq!(
            cat.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(),
            ["/bin/cat", "/bin/tar", "/sbin/cat"]
        );
        assert!(select(
            &wanted,
            &found,
            &BTreeSet::new(),
            &["absent".into()],
            &tar(&fixture)
        )
        .is_err());
        let (record, _) = live.record(&image("base")).unwrap();
        let program = |version: &str| Program {
            wonderland: "wonder".into(),
            guskit: None,
            breengel: None,
            breenix: None,
            version: version.into(),
        };
        let record = live
            .install(
                record,
                sync("next", "base", &["tar"], changes),
                &fixture.path("built"),
                BTreeMap::from([("tar".into(), program("0.1.7"))]),
            )
            .unwrap();
        assert_eq!(record.commit.as_deref(), Some("base"));
        assert_eq!(fixture.record()["commit"], "base");
        assert_eq!(fixture.record()["syncs"][0]["commit"], "next");
        assert!(fixture.record()["wonderland"].is_null());
        assert_eq!(fixture.record()["programs"]["tar"]["version"], "0.1.7");
        // A whole sync says it of every program.
        let all = BTreeMap::from([("cat".into(), program("0.1.2"))]);
        let next = sync("next", "base", &[], Vec::new());
        let built = fixture.path("built");
        let record = live.install(record, next, &built, all.clone()).unwrap();
        assert_eq!(record.wonderland.as_deref(), Some("wonder"));
        assert_eq!(record.guskit.as_deref(), Some("kit"));
        assert_eq!(record.breengel.as_deref(), Some("gl"));
        assert_eq!(record.programs, all);
    });
}

#[test]
fn a_sync_without_names_takes_the_programs_whose_sources_changed() {
    let files = tempfile::tempdir().unwrap();
    let source = files.path();
    let wonderland = source.join("build/wonderland");
    fs::create_dir_all(&wonderland).unwrap();
    git(&wonderland, &["init", "-q"]).unwrap();
    let members = |names: &str| format!("[workspace]\nmembers = [{names}]\nresolver = \"2\"\n");
    let old = commit(
        &wonderland,
        &[
            ("userland/Cargo.toml", &members("\"cat\"")),
            ("userland/cat/src/lib.rs", "old"),
            ("userland/tac/src/lib.rs", "old"),
            ("userland/tac/suite/a", "old"),
            ("userland/tac/fonts/a", "old"),
            ("userland/crates/bu-text/src/lib.rs", "old"),
        ],
    );
    let program = |inputs: &[&str]| Source {
        version: "0.1.0".into(),
        inputs: inputs.iter().map(|path| path.to_string()).collect(),
    };
    let sources = BTreeMap::from([
        (
            "cat".to_owned(),
            program(&["userland/cat", "userland/crates/bu-text"]),
        ),
        (
            "init".to_owned(),
            program(&["userspace/commands/init", "userland/crates/bu-text"]),
        ),
        (
            "btest".to_owned(),
            program(&["userspace/commands/btest", "userland/tac/fonts/a"]),
        ),
        ("tac".to_owned(), program(&["userland/tac"])),
    ]);
    fs::create_dir_all(source.join("userspace/programs")).unwrap();
    fs::write(source.join("userspace/programs/Cargo.toml"), "").unwrap();
    let mut record = Record {
        image: image("base"),
        commit: Some("base".into()),
        wonderland: None,
        guskit: None,
        breengel: None,
        factory: None,
        outstanding: None,
        programs: BTreeMap::new(),
        syncs: Vec::new(),
    };
    let names = |record: &Record, to: &str| changed(source, record, to, &sources).unwrap();
    assert!(changed(source, &record, &old, &sources).is_err());
    record.wonderland = Some(old.clone());
    assert!(names(&record, &old).is_empty());

    let suite = commit(
        &wonderland,
        &[
            ("userland/Cargo.toml", &members("\"cat\", \"tac\"")),
            ("userland/tac/suite/a", "new"),
        ],
    );
    assert!(names(&record, &suite).is_empty());
    let shared = commit(
        &wonderland,
        &[("userland/crates/bu-text/src/lib.rs", "new")],
    );
    assert_eq!(names(&record, &shared), ["cat", "init"]);
    // cat was synced by name since.
    let wonderland_commit = shared.clone();
    let version = "0.1.0".into();
    let synced = Program {
        wonderland: wonderland_commit,
        guskit: None,
        breengel: None,
        breenix: None,
        version,
    };
    record.programs.insert("cat".into(), synced);
    assert_eq!(names(&record, &shared), ["init"]);
    // From a Breenix commit that does not have all of the box's.
    record.programs.get_mut("cat").unwrap().breenix = Some("older".into());
    let written = libjson::to_string(&record.programs["cat"]);
    assert_eq!(libjson::from_str::<Program>(&written).unwrap(), record.programs["cat"]);
    assert_eq!(names(&record, &shared), ["cat", "init"]);
    record.programs.get_mut("cat").unwrap().breenix = None;
    // A setting of the workspace can reach every program.
    let text = members("\"cat\", \"tac\"") + "[profile.release]\nlto = true\n";
    let settings = commit(&wonderland, &[("userland/Cargo.toml", &text)]);
    assert_eq!(names(&record, &settings), ["btest", "cat", "init", "tac"]);
    record.wonderland = Some(settings);
    record.programs.clear();
    let font = commit(&wonderland, &[("userland/tac/fonts/a", "new")]);
    assert_eq!(names(&record, &font), ["btest", "tac"]);
}

#[test]
fn gus_kit_goes_out_when_its_own_sources_changed() {
    let files = tempfile::tempdir().unwrap();
    let kit = files.path().join("build/guskit");
    fs::create_dir_all(&kit).unwrap();
    git(&kit, &["init", "-q"]).unwrap();
    let old = commit(&kit, &[("app/src/guskit.rs", "old"), ("README.md", "old")]);
    let text = commit(&kit, &[("README.md", "new")]);
    let new = commit(&kit, &[("libs/libcollab/src/lib.rs", "new")]);
    let mut record = Record {
        image: image("base"),
        commit: Some("base".into()),
        wonderland: None,
        guskit: None,
        breengel: None,
        factory: None,
        outstanding: None,
        programs: BTreeMap::new(),
        syncs: Vec::new(),
    };
    let differs = |record: &Record, to: &str| guskit_differs(files.path(), record, to).unwrap();
    // An image that has it from Breenix's own tree.
    assert!(differs(&record, &old));
    record.guskit = Some(old);
    assert!(!differs(&record, &text) && differs(&record, &new));
    let synced = Program {
        wonderland: "wonder".into(),
        guskit: Some(new.clone()),
        breengel: Some("gl".into()),
        breenix: None,
        version: "0.1.0".into(),
    };
    let written = libjson::to_string(&synced);
    assert_eq!(libjson::from_str::<Program>(&written).unwrap(), synced);
    record.programs.insert("guskit".into(), synced);
    assert!(!differs(&record, &new));
    record.programs.get_mut("guskit").unwrap().breenix = Some("older".into());
    assert!(differs(&record, &new));
}

#[test]
fn a_library_of_breengel_takes_the_programs_that_use_it() {
    let files = tempfile::tempdir().unwrap();
    let source = files.path();
    let breengel = source.join("build/breengel");
    fs::create_dir_all(&breengel).unwrap();
    git(&breengel, &["init", "-q"]).unwrap();
    let old = commit(&breengel, &[("crates/libgfx/src/lib.rs", "old"), ("README.md", "old")]);
    let text = commit(&breengel, &[("README.md", "new"), ("crates/libgfx/tests/a.rs", "new")]);
    let picture = commit(&breengel, &[("crates/libgfx/src/lib.rs", "new")]);
    let check = commit(&breengel, &[("crates/stream/src/draw.rs", "new")]);
    let system = commit(&breengel, &[("breenix/system/src/lib.rs", "new")]);
    fs::create_dir_all(source.join("userspace/programs")).unwrap();
    fs::write(source.join("userspace/programs/Cargo.toml"), "").unwrap();
    let program = |inputs: &[&str]| Source {
        version: "0.1.0".into(),
        inputs: inputs.iter().map(|path| path.to_string()).collect(),
    };
    let sources = BTreeMap::from([
        ("cat".to_owned(), program(&["userland/cat", "libs/gpu-abi"])),
        ("guskit".to_owned(), program(&["guskit/app", "libs/libgfx", "libs/system", "libs/gpu-abi"])),
        ("true".to_owned(), program(&["userland/true"])),
    ]);
    let mut record = Record {
        image: image("base"),
        commit: Some("base".into()),
        wonderland: None,
        guskit: None,
        breengel: Some(old.clone()),
        factory: None,
        outstanding: None,
        programs: BTreeMap::new(),
        syncs: Vec::new(),
    };
    let names = |record: &Record, to: &str| Vec::from_iter(redrawn(source, record, to, &sources).unwrap());
    assert_eq!(names(&record, &old), [""; 0]);
    assert_eq!(names(&record, &text), [""; 0]);
    assert_eq!(names(&record, &picture), ["guskit"]);
    assert_eq!(names(&record, &check), ["cat", "guskit"]);
    // A sync by name brought this one since.
    let synced = Program {
        wonderland: "wonder".into(),
        guskit: Some("kit".into()),
        breengel: Some(check.clone()),
        breenix: None,
        version: "0.1.0".into(),
    };
    record.programs.insert("guskit".into(), synced);
    assert_eq!(names(&record, &check), ["cat"]);
    assert_eq!(names(&record, &system), ["cat", "guskit"]);
    assert_eq!(names(&record, &old), ["guskit"]);
}

#[test]
fn a_setting_for_one_package_reaches_the_programs_built_from_it() {
    let files = tempfile::tempdir().unwrap();
    let repo = files.path();
    git(repo, &["init", "-q"]).unwrap();
    let program = |inputs: &[&str]| Source {
        version: "0.1.0".into(),
        inputs: inputs.iter().map(|path| path.to_string()).collect(),
    };
    let sources = BTreeMap::from([
        ("cat".to_owned(), program(&["userland/cat"])),
        (
            "diff".to_owned(),
            program(&["userland/crates/bu-diff", "userland/diff"]),
        ),
    ]);
    let manifest = "[workspace]\nmembers = [\"cat\"]\n\n[workspace.dependencies]\na = \"1\"\n\n\
                    [profile.release]\nopt-level = \"z\"\n";
    let old = commit(repo, &[("userland/Cargo.toml", manifest)]);
    let section = |name: &str| {
        format!("{manifest}\n# Why.\n[profile.release.package.{name}]\nopt-level = 3\n")
    };
    let every = Some(vec!["cat", "diff"]);
    for (text, expected) in [
        (section("bu-diff"), Some(vec!["diff"])),
        (section("cat"), Some(vec!["cat"])),
        (section("\"*\""), None),
        (manifest.replace("\"z\"", "3"), None),
        // What uses a new entry has a new manifest of its own.
        (
            manifest.replace("a = \"1\"", "a = \"1\"\nb = \"1\""),
            Some(vec![]),
        ),
        (manifest.replace("a = \"1\"", "a = \"2\""), None),
    ] {
        let new = commit(repo, &[("userland/Cargo.toml", &text)]);
        for (from, to) in [(&old, &new), (&new, &old)] {
            let changed = changed_inputs(repo, from, to, &sources).unwrap();
            let names = sources.iter().filter(|(_, program)| {
                let differs = |changed: &BTreeSet<_>| !changed.is_disjoint(&program.inputs);
                changed.as_ref().is_none_or(differs)
            });
            let names: Vec<_> = names.map(|(name, _)| name.as_str()).collect();
            assert_eq!(Some(names), expected.clone().or(every.clone()), "{text}");
        }
    }
}

#[test]
fn a_program_s_sources_are_what_it_embeds_too_and_an_adapter_is_not_a_program() {
    let files = tempfile::tempdir().unwrap();
    let source = files.path().canonicalize().unwrap();
    let write = |name: &str, text: &str| {
        let path = source.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    let package = |name: &str, rest: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{rest}")
    };
    let members = |names: &str| format!("[workspace]\nresolver = \"2\"\nmembers = [{names}]\n");
    write("userland/Cargo.toml", &members(r#""sys", "cat""#));
    write("userland/sys/Cargo.toml", &package("sys", ""));
    write(
        "userland/sys/src/lib.rs",
        r#"const A: &str = include_str!("../../RELEASE");"#,
    );
    write("userland/sys/src/bin/sys.rs", "fn main() {}");
    write("userland/RELEASE", "1");
    let sys = "[dependencies]\nsys = { path = \"../sys\" }\n";
    write("userland/cat/Cargo.toml", &package("cat", sys));
    write("userland/cat/src/main.rs", "fn main() {}");
    write("userland/cat/fonts/a", "font");
    write("userspace/commands/Cargo.toml", &members(r#""btest""#));
    write("userspace/commands/btest/Cargo.toml", &package("btest", ""));
    write(
        "userspace/commands/btest/src/main.rs",
        r#"const A: &[u8] = include_bytes!("../../../../userland/cat/fonts/a"); fn main() {}"#,
    );
    let kit = "[workspace]\n[[bin]]\nname = \"guskit\"\npath = \"src/guskit.rs\"\n";
    write("build/guskit/app/Cargo.toml", &package("guskit", kit));
    write("build/guskit/app/src/guskit.rs", "fn main() {}");
    symlink("build/guskit", source.join("guskit")).unwrap();
    let found: Vec<_> = sources(&source, true)
        .unwrap()
        .into_iter()
        .map(|(name, program)| (name, Vec::from_iter(program.inputs).join(" ")))
        .collect();
    let expected = [
        ("btest", "userland/cat/fonts/a userspace/commands/btest"),
        ("cat", "userland/RELEASE userland/cat userland/sys"),
        ("guskit", "guskit/app"),
    ];
    assert_eq!(
        found,
        expected.map(|(name, inputs)| (name.into(), inputs.into()))
    );
}

#[test]
fn an_option_without_its_value_is_refused() {
    let parse = |words: &str| {
        let words: Vec<_> = words.split(' ').map(str::to_owned).collect();
        parse(&words)
    };
    for words in [
        "--commit main --wonderland",
        "--commit main --wonderland ",
        "cat --commit",
    ] {
        assert!(parse(words).unwrap_err().to_string().starts_with("usage"));
    }
    let action = parse("cat --wonderland topic").unwrap();
    assert!(
        matches!(action, Action::Sync { wonderland, guskit: None, .. } if wonderland == "topic")
    );
    let action = parse("guskit --guskit topic").unwrap();
    assert!(
        matches!(action, Action::Sync { wonderland, guskit, .. } if wonderland == "main" && guskit.as_deref() == Some("topic"))
    );
    let action = parse("--commit main --breengel topic").unwrap();
    assert!(matches!(action, Action::Sync { breengel, .. } if breengel.as_deref() == Some("topic")));
}

#[test]
fn a_gus_kit_that_an_older_breenix_cannot_take_is_refused() {
    let files = tempfile::tempdir().unwrap();
    let repo = files.path();
    git(repo, &["init", "-q"]).unwrap();
    let old = commit(repo, &[("userspace/programs/src/guskit.rs", "")]);
    symlink("build/guskit", repo.join("guskit")).unwrap();
    let new = commit(repo, &[]);
    let wanted = |commit: &str, asked: Option<&str>| {
        takes(repo, commit, "guskit", "Gus Kit", asked).map_err(|error| error.to_string())
    };
    assert_eq!(wanted(&new, None), Ok(true));
    assert_eq!(wanted(&new, Some("topic")), Ok(true));
    assert_eq!(wanted(&old, None), Ok(false));
    let error = wanted(&old, Some("topic")).unwrap_err();
    assert!(error.contains(&old) && error.contains("Gus Kit topic"));
}

#[test]
fn an_older_box_is_refused() {
    let files = tempfile::tempdir().unwrap();
    let repo = files.path();
    git(repo, &["init", "-q"]).unwrap();
    let [old, needed, new] = ["1", "2", "3"].map(|text| commit(repo, &[("kernel", text)]));
    let package = "[package]\nname = \"libbreenix\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    let placeholder =
        format!("{package}[package.metadata]\nbreenix = '{needed}' # the oldest\n[workspace]\n");
    let refused = |kernel: &str, commit: &str| {
        let error = require(repo, "Wonderland", &placeholder, kernel, commit).unwrap_err();
        error.to_string()
    };
    require(repo, "Wonderland", &placeholder, &needed, &new).unwrap();
    require(repo, "Wonderland", package, &old, &old).unwrap();
    require(
        repo,
        "Wonderland",
        &placeholder.replace(&format!("'{needed}'"), "1"),
        &new,
        &new,
    )
    .unwrap_err();
    assert!(refused(&old, &new).contains(&format!("the kernel of {old}")));
    assert!(refused(&new, &old).contains(&format!("the libbreenix of {old}")));
    assert!(refused("absent", &new).contains("run git fetch"));
    // Gus Kit's manifest names programs and libraries by their paths.
    let kit = placeholder.clone()
        + "[[bin]]\nname = \"kit\"\npath = \"src/kit.rs\"\n[dependencies]\nbgl = { path = \"../../libs/bgl\" }\n";
    require(repo, "Gus Kit", &kit, &needed, &new).unwrap();
    require(repo, "Gus Kit", &kit, &old, &new).unwrap_err();
}

#[test]
fn programs_older_than_the_kernel_can_run_are_refused() {
    let files = tempfile::tempdir().unwrap();
    let repo = files.path();
    git(repo, &["init", "-q"]).unwrap();
    let package = "[package]\nname = \"kernel\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    let [old, programs] = ["1", "2"]
        .map(|text| commit(repo, &[("kernel/Cargo.toml", package), ("libs/libbreenix", text)]));
    let manifest = format!("{package}[package.metadata]\nprograms = \"{programs}\"\n[[bin]]\nname = \"kernel\"\n");
    let kernel = commit(repo, &[("kernel/Cargo.toml", &manifest)]);
    require_programs(repo, &old, &old).unwrap();
    require_programs(repo, &kernel, &programs).unwrap();
    let error = require_programs(repo, &kernel, &old).unwrap_err().to_string();
    assert!(error.contains(&programs) && error.contains("Sync with --commit origin/main"));
}

#[test]
fn a_named_command_is_laid_out_as_the_image_has_it() {
    let scratch = tempfile::tempdir().unwrap();
    let at = |name: &str| scratch.path().join(name);
    fs::create_dir_all(at("programs")).unwrap();
    fs::write(at("programs/write.elf"), "write").unwrap();
    fs::write(at("programs/bracket.elf"), "bracket").unwrap();
    fs::write(at("programs/psh.elf"), "psh").unwrap();
    fs::write(at("programs/mkfs-ext4.elf"), "mkfs-ext4").unwrap();
    fs::write(at("programs/yescrypt-hash.elf"), "yescrypt-hash").unwrap();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let [root, programs, owners] =
        ["root", "programs", "owners"].map(|name| at(name).display().to_string());
    let tree = lay_out(&repo, &root, &programs, &owners, None).unwrap();
    let file = |text: &str, mode: &str, gid| Node::File {
        sha256: format!("{:x}", Sha256::digest(text)),
        size: text.len() as u64,
        mode: mode.into(),
        uid: 0,
        gid,
    };
    assert_eq!(tree["/usr/bin/write"].node, file("write", "2755", 5));
    let files = |name: &str| -> Vec<_> {
        let only = [name.to_owned()];
        let changes = select(&tree, &Tree::new(), &BTreeSet::new(), &only, &Tree::new()).unwrap();
        let mut changes: Vec<_> = changes
            .into_iter()
            .map(|change| (change.path, change.new.unwrap().node))
            .collect();
        changes.retain(|(_, node)| !matches!(node, Node::Dir { .. }));
        changes.into_iter().map(|(path, _)| path).collect()
    };
    for name in ["[", "bracket"] {
        assert_eq!(files(name), ["/bin/[", "/usr/bin/[", "/usr/libexec/breenix/bracket"]);
    }
    let helper = "/usr/libexec/yescrypt-hash";
    assert_eq!(tree[helper].node, file("yescrypt-hash", "755", 0));
    assert_eq!(files("yescrypt-hash"), [helper]);
    let mkfs = [
        "/sbin/mkfs-ext4",
        "/sbin/mkfs.ext4",
        "/usr/sbin/mkfs-ext4",
        "/usr/sbin/mkfs.ext4",
    ];
    assert_eq!(files("mkfs-ext4"), mkfs);
    for name in ["psh", "sh"] {
        let all = ["/bin/ash", "/bin/psh", "/bin/sh", "/usr/bin/ash", "/usr/bin/psh", "/usr/bin/sh"];
        assert_eq!(files(name), all);
    }
}

#[test]
fn a_build_may_see_origin_main_move_but_not_its_own_sources() {
    let files = tempfile::tempdir().unwrap();
    let repo = files.path();
    git(repo, &["init", "-q"]).unwrap();
    git(repo, &["config", "core.fileMode", "false"]).unwrap();
    let main = |to: &str| git(repo, &["update-ref", "refs/remotes/origin/main", to]).unwrap();
    let old = commit(repo, &[(".gitignore", "/target\n"), ("Cargo.lock", "old")]);
    let layout = "mkdir -p \"$1/bin\" \"$1/sbin\" \"$1/usr\"\n: > \"$BREENIX_EXT2_OWNERS\"\n";
    let fork = "#!/bin/sh\ngit update-ref refs/remotes/origin/main HEAD\n";
    let head = commit(
        repo,
        &[
            ("scripts/rust-fork.sh", fork),
            ("scripts/install-layout.sh", layout),
            ("userspace/programs/build_plan.py", ""),
            ("userspace/programs/build.sh", "#!/bin/sh\n"),
        ],
    );
    for script in ["scripts/rust-fork.sh", "userspace/programs/build.sh"] {
        fs::set_permissions(repo.join(script), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let only = ["cat".to_owned()];

    // The move also makes the checkout's commit an ancestor of origin/main.
    main(&old);
    build(repo, "aarch64", &only).unwrap();
    let moved = git(repo, &["rev-parse", "origin/main"]).unwrap();
    assert_eq!(String::from_utf8(moved).unwrap().trim(), head);

    commit(
        repo,
        &[(
            "userspace/programs/build.sh",
            "#!/bin/sh\necho new > Cargo.lock\n",
        )],
    );
    let error = build(repo, "aarch64", &only).err().unwrap();
    assert_eq!(error.to_string(), "the build changed its sources");
}

#[test]
fn the_text_orders_a_new_font_and_a_license_go_without_a_build_and_by_themselves() {
    let files = tempfile::tempdir().unwrap();
    let repo = files.path();
    git(repo, &["init", "-q"]).unwrap();
    // A build would stop here: there is no build script.
    let layout = "mkdir -p \"$1/bin\" \"$1/sbin\" \"$1/usr/share\"\n: > \"$BREENIX_EXT2_OWNERS\"\n";
    let old = [
        (".gitignore", "/target\n"),
        ("scripts/install-layout.sh", layout),
    ];
    let old = commit(repo, &old);
    git(repo, &["update-ref", "refs/remotes/origin/main", &old]).unwrap();
    let font = format!("{FONTS}/New.ttf");
    let license = format!("{LICENSES}/breenix/licenses/New.txt");
    let only = [ORDERS, CERTIFICATES, &font, &license].map(str::to_owned);
    let (_built, tree) = build(repo, "aarch64", &only).unwrap();
    // An older Wonderland has no such file.
    assert!(!tree.contains_key(ORDERS));

    let data = [
        ("userland/data/collation/orders", "a b c"),
        ("fonts/New.ttf", "letters"),
        ("licenses/New.txt", "terms"),
        ("scripts/licenses.py", "print('breenix/licenses/New.txt\\tlicenses/New.txt')\n"),
        ("scripts/ca-certificates.py", "import sys\nopen(sys.argv[1] + '/ca-certificates.crt', 'w').write('roots')\n"),
    ];
    commit(repo, &data);
    let (built, mut wanted) = build(repo, "aarch64", &only).unwrap();
    let Node::File { mode, uid, gid, .. } = &wanted[ORDERS].node else {
        panic!("{:?}", wanted[ORDERS]);
    };
    assert_eq!((mode.as_str(), *uid, *gid), ("644", 0, 0));

    let fixture = Fixture::new();
    // The test cannot give a file to root.
    for entry in wanted.values_mut() {
        if let Node::File { uid, gid, .. } | Node::Dir { uid, gid, .. } = &mut entry.node {
            (*uid, *gid) = (fixture.uid, fixture.gid);
        }
    }
    let cat = fixture.built("bin/cat", "cat", "755");
    wanted.insert(cat.0, cat.1);
    fixture.with(|live| {
        let changes = || {
            let (record, _) = live.record(&image("base")).unwrap();
            let (found, left) = live.survey(&wanted, &only, &record).unwrap();
            select(&wanted, &found, &left, &only, &Tree::new()).unwrap()
        };
        let first = changes();
        let paths: Vec<_> = first.iter().map(|change| change.path.as_str()).collect();
        let texts = format!("{LICENSES}/breenix");
        let folder = format!("{texts}/licenses");
        let expected = [
            "/usr/share", "/usr/share/ca-certificates", CERTIFICATES, LICENSES, &texts, &folder, &license,
            FONTS, &font, "/usr/share/wonderland", ORDERS,
        ];
        assert_eq!(paths, expected);
        let next = sync("next", "base", &[ORDERS, CERTIFICATES, &font, &license], first);
        let (record, _) = live.record(&image("base")).unwrap();
        live.install(record, next, built.path(), BTreeMap::new())
            .unwrap();
        let text = fs::read_to_string(fixture.path("box").join(&ORDERS[1..])).unwrap();
        assert_eq!(text, "a b c");
        // Programs look for the certificates in /etc.
        let link = fixture.path("box/etc/ssl/certs/ca-certificates.crt");
        assert_eq!(fs::read_link(link).unwrap(), Path::new(CERTIFICATES));
        assert_eq!(changes(), []);
        // The next sync reads that the box has both.
        let current = fixture.path("box").join(&TOOLCHAIN[1..]);
        fs::create_dir_all(&current).unwrap();
        fs::write(current.join("CURRENT"), "id\n").unwrap();
        let (has, current) = live.data().unwrap();
        assert_eq!(current, "id\n");
        // An image without a toolchain names its processor.
        fs::remove_file(fixture.path("box").join(&TOOLCHAIN[1..]).join("CURRENT")).unwrap();
        let (_, current) = live.data().unwrap();
        assert!(["arm64\n", "aarch64\n", "x86_64\n"].contains(&current.as_str()), "{current}");
        let digest = |text: &str| format!("{:x}", Sha256::digest(text));
        let expected = [
            (CERTIFICATES.into(), digest("roots")),
            (license.clone(), digest("terms")),
            (font.clone(), digest("letters")),
            (ORDERS.into(), digest("a b c")),
        ];
        assert_eq!(has, BTreeMap::from(expected));
    });
}

#[test]
fn manual_pages_come_with_a_sync_and_go_with_their_command() {
    let files = tempfile::tempdir().unwrap();
    let repo = files.path();
    git(repo, &["init", "-q"]).unwrap();
    let layout = "mkdir -p \"$1/bin\" \"$1/sbin\" \"$1/usr/share/man\"\n: > \"$BREENIX_EXT2_OWNERS\"\n";
    let pages = "import os, sys\nos.mkdir(sys.argv[1] + '/man1')\n\
                 for name, text in (('man1/new.1', 'new'), ('man1/cat.1', 'cat 2'), ('man1/ls.1', 'ls'),\n\
                 ('whatis', 'cat\\t1\\tx\\nls\\t1\\tx\\nnew\\t1\\tx\\n')):\n    open(sys.argv[1] + '/' + name, 'w').write(text)\n";
    let sources = [
        (".gitignore", "/target\n"),
        ("scripts/install-layout.sh", layout),
        ("scripts/manuals.py", pages),
    ];
    let head = commit(repo, &sources);
    git(repo, &["update-ref", "refs/remotes/origin/main", &head]).unwrap();
    let page = |name: &str| format!("{MANUALS}/{name}");

    let fixture = Fixture::new();
    let man = fixture.path("box/usr/share/man/man1");
    fs::create_dir_all(&man).unwrap();
    // Two pages of commands that are gone, one of which somebody changes, and one that somebody put there.
    for (name, text) in [("cat.1", "cat"), ("ls.1", "ls"), ("gone.1", "gone"), ("edited.1", "edited"), ("own.1", "own")] {
        fs::write(man.join(name), text).unwrap();
        fs::set_permissions(man.join(name), fs::Permissions::from_mode(0o644)).unwrap();
    }
    // The index names all of them, and what it names proves nothing.
    fs::write(man.join("../whatis"), "cat\t1\tx\nedited\t1\tx\ngone\t1\tx\nls\t1\tx\nown\t1\tx\n").unwrap();
    fixture.with(|live| {
        let (has, _) = live.data().unwrap();
        assert_eq!(has.len(), 6);
        // An earlier sync, of some programs, brought these.
        let (mut record, _) = live.record(&image("base")).unwrap();
        let brought = live.inventory(&["cat.1", "gone.1", "edited.1"].map(|name| page(&format!("man1/{name}")))).unwrap();
        let brought = brought.into_iter().map(|(path, entry)| Change { name: path.clone(), path, old: None, new: Some(entry) });
        record.syncs.push(sync("base", "base", &["cat"], brought.collect()));
        fs::write(man.join("edited.1"), "edited by hand").unwrap();
        let sent = data(repo).unwrap();
        let pages: BTreeSet<_> = sent.iter().map(|(path, _)| path.clone()).collect();
        let (gone, same) = live.pages_gone(&record, &pages).unwrap();
        assert!(gone.keys().eq(&["man1/edited.1", "man1/gone.1"].map(page)));
        assert!(same.iter().eq(&[page("man1/gone.1")]));
        // A checkout from before the script takes none away.
        assert!(live.pages_gone(&record, &BTreeSet::new()).unwrap().0.is_empty());

        let differs = |(path, file): (String, PathBuf)| {
            let digest = format!("{:x}", Sha256::digest(fs::read(file).unwrap()));
            (has.get(&path) != Some(&digest)).then_some(path)
        };
        let only: Vec<_> = sent.into_iter().filter_map(differs).collect();
        assert_eq!(only, ["man1/cat.1", "man1/new.1", "whatis"].map(page));
        let (built, mut wanted) = build(repo, "aarch64", &only).unwrap();
        assert!(!wanted.contains_key(&page("man1/ls.1")));
        // The test cannot give a file to root.
        for entry in wanted.values_mut() {
            if let Node::File { uid, gid, .. } | Node::Dir { uid, gid, .. } = &mut entry.node {
                (*uid, *gid) = (fixture.uid, fixture.gid);
            }
        }
        let (mut found, mut left) = live.survey(&wanted, &only, &record).unwrap();
        found.extend(gone);
        left.extend(same);
        let changes = select(&wanted, &found, &left, &only, &Tree::new()).unwrap();
        let said: Vec<_> = changes.iter().map(|change| (change.path.clone(), change.new.is_some())).collect();
        let expected = [("man1/cat.1", true), ("man1/new.1", true), ("whatis", true), ("man1/gone.1", false)];
        assert_eq!(said, expected.map(|(name, new)| (page(name), new)));
        let names: Vec<_> = only.iter().map(String::as_str).collect();
        live.install(record, sync("next", "base", &names, changes), built.path(), BTreeMap::new()).unwrap();
        let text = |name: &str| fs::read_to_string(man.join(name)).ok();
        assert_eq!(["cat.1", "new.1", "ls.1", "gone.1", "edited.1", "own.1"].map(text).map(Option::unwrap_or_default),
                   ["cat 2", "new", "ls", "", "edited by hand", "own"]);
    });
}

#[test]
fn the_shared_library_is_replaced_whole_and_its_old_users_are_named() {
    let files = tempfile::tempdir().unwrap();
    let repo = files.path();
    git(repo, &["init", "-q"]).unwrap();
    let layout = "mkdir -p \"$1/bin\" \"$1/sbin\" \"$1/usr\"\n: > \"$BREENIX_EXT2_OWNERS\"\n";
    let recipe = "#!/bin/sh\nset -e\nkd=userspace/programs/target/kd/aarch64\nmkdir -p $kd\n\
                  case $3 in\n--kd-libc) echo new libc > $kd/libc.so ;;\n\
                  --kd-loader) echo new loader > $kd/ld-breenix.so ;;\n*) exit 1 ;;\nesac\n";
    let head = commit(
        repo,
        &[
            (".gitignore", "target\n"),
            ("scripts/rust-fork.sh", "#!/bin/sh\n"),
            ("scripts/install-layout.sh", layout),
            ("userspace/programs/build.sh", recipe),
        ],
    );
    git(repo, &["config", "core.fileMode", "false"]).unwrap();
    git(repo, &["update-ref", "refs/remotes/origin/main", &head]).unwrap();
    for script in ["scripts/rust-fork.sh", "userspace/programs/build.sh"] {
        fs::set_permissions(repo.join(script), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let only = LIBRARIES.map(str::to_owned);
    let (built, mut wanted) = build(repo, "aarch64", &only).unwrap();

    let fixture = Fixture::new();
    for entry in wanted.values_mut() {
        if let Node::File { uid, gid, .. } | Node::Dir { uid, gid, .. } = &mut entry.node {
            (*uid, *gid) = (fixture.uid, fixture.gid);
        }
    }
    fs::create_dir(fixture.path("box/lib")).unwrap();
    fixture.installed("lib/libc.so", "old");
    let mut running = fs::File::open(fixture.path("box/lib/libc.so")).unwrap();
    let process = |pid: u32, name: &str, maps: &str| {
        let directory = fixture.path(&format!("box/proc/{pid}"));
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("comm"), format!("{name}\n")).unwrap();
        fs::write(directory.join("maps"), maps).unwrap();
    };
    process(
        12,
        "sshd",
        "10000-20000 r-xp 00000000 00:01 7          /usr/sbin/sshd (deleted)\n\
         20000-30000 rw-p 00000000 00:01 7          /usr/sbin/sshd (deleted)\n\
         30000-40000 r-xp 00000000 00:01 8          /lib/libc.so (deleted)\n",
    );
    process(
        3,
        "less",
        "10000-20000 r-xp 00000000 00:01 9          /usr/bin/less\n\
         20000-30000 rw-p 00000000 00:01 5          /tmp/scratch (deleted)\n",
    );
    fixture.with(|live| {
        let (record, _) = live.record(&image("base")).unwrap();
        let (found, left) = live.survey(&wanted, &only, &record).unwrap();
        let changes = select(&wanted, &found, &left, &only, &Tree::new()).unwrap();
        let paths: Vec<_> = changes.iter().map(|change| change.path.as_str()).collect();
        assert_eq!(paths, ["/lib/ld-breenix.so", "/lib/libc.so"]);
        let next = sync("next", "base", &LIBRARIES, changes);
        let (record, _) = live.record(&image("base")).unwrap();
        live.install(record, next, built.path(), BTreeMap::new())
            .unwrap();
        let text = fs::read_to_string(fixture.path("box/lib/libc.so")).unwrap();
        assert_eq!(text, "new libc\n");
        let mut old = String::new();
        std::io::Read::read_to_string(&mut running, &mut old).unwrap();
        assert_eq!(old, "old");
        let sshd = Outdated {
            pid: 12,
            name: "sshd".into(),
            files: ["/lib/libc.so", "/usr/sbin/sshd"].map(str::to_owned).into(),
        };
        assert_eq!(live.outdated().unwrap(), [sshd]);
    });
}

#[test]
fn a_local_command_with_a_shipped_name_stays() {
    let fixture = Fixture::new();
    fixture.installed("bin/cat", "cat");
    fixture.installed("usr/bin/cat", "mine");
    let wanted = Tree::from([fixture.built("bin/cat", "cat", "755")]);
    let live = fixture.with(|live| live.inventory(&candidates(&wanted)).unwrap());
    assert_eq!(
        select(&wanted, &live, &BTreeSet::new(), &[], &Tree::new()).unwrap(),
        []
    );
}

#[test]
fn a_link_of_the_box_s_own_to_a_shipped_program_stays_and_follows_it() {
    let fixture = Fixture::new();
    fixture.installed("usr/bin/teapot", "old");
    symlink("teapot", fixture.path("box/usr/bin/nginx")).unwrap();
    let wanted = Tree::from([fixture.built("usr/bin/teapot", "new", "755")]);
    fixture.with(|live| sync_to(&fixture, live, "next", 1, &wanted).unwrap());
    let nginx = fixture.path("box/usr/bin/nginx");
    assert_eq!(fs::read_link(&nginx).unwrap(), Path::new("teapot"));
    assert_eq!(fs::read_to_string(&nginx).unwrap(), "new");
}

#[test]
fn an_sshd_brings_its_settings_to_a_box_that_has_none() {
    let fixture = Fixture::new();
    let settings = fixture.path("box/etc/ssh/sshd_config");
    let send = |program: &str, text: &str| {
        let wanted = Tree::from([fixture.built(program, text, "755")]);
        fixture.with(|live| sync_to(&fixture, live, text, 1, &wanted).unwrap());
    };
    send("usr/bin/teapot", "first");
    assert!(!settings.exists());
    // Files of the administrator, one of them with a name that bdev could think of.
    let folder = settings.parent().unwrap();
    fs::create_dir_all(folder).unwrap();
    let own = ["sshd_config.bdev-new", "sshd_config.old"].map(|name| folder.join(name));
    for path in &own {
        fs::write(path, "Port 2222\n").unwrap();
    }
    send("usr/sbin/sshd", "second");
    for path in &own {
        assert_eq!(fs::read_to_string(path).unwrap(), "Port 2222\n");
    }
    let text = fs::read_to_string(&settings).unwrap();
    assert!(text.contains("\nPasswordAuthentication no\n") && text.contains("\nPermitRootLogin no\n"));
    assert_eq!(settings.metadata().unwrap().mode() & 0o7777, 0o644);
    assert_eq!(fs::read_dir(folder).unwrap().count(), 3);
    fs::write(&settings, "Port 2022\n").unwrap();
    send("usr/sbin/sshd", "third");
    assert_eq!(fs::read_to_string(&settings).unwrap(), "Port 2022\n");
}

#[test]
fn the_settings_for_sshd_take_no_name_that_is_in_use() {
    let fixture = Fixture::new();
    let folder = fixture.path("box/etc/ssh");
    let names = || fs::read_dir(&folder).unwrap().count();
    let wanted = Tree::from([fixture.built("usr/sbin/sshd", "new", "755")]);
    // The name of the sync's own directory is taken.
    let taken = folder.join(".userland-sync-1");
    fs::create_dir_all(&taken).unwrap();
    fs::write(taken.join("new-0"), "Port 2222\n").unwrap();
    fixture.with(|live| sync_to(&fixture, live, "next", 1, &wanted).unwrap_err());
    assert_eq!(fs::read_to_string(taken.join("new-0")).unwrap(), "Port 2222\n");
    assert_eq!(names(), 1);
    // Someone writes the settings while the sync does.
    let settings = folder.join("sshd_config");
    let line = format!("printf 'Port 2222\\n' > '{}'", settings.display());
    let sync = fixture.first("sync", &line);
    fixture.with(|live| sync_to(&fixture, live, "next", 2, &wanted).unwrap_err());
    fs::write(fixture.path("tools/sync"), sync).unwrap();
    assert_eq!(fs::read_to_string(&settings).unwrap(), "Port 2222\n");
    assert_eq!(names(), 2);
    assert!(!fixture.path("box/usr/sbin/sshd").exists());
}

#[test]
fn a_whole_sync_takes_an_old_image_s_busybox_off_the_box() {
    let fixture = Fixture::new();
    let corpus = "usr/libexec/breenix/libc/bin";
    fs::create_dir_all(fixture.path("box").join(corpus)).unwrap();
    // Images before psh was the shell had one file under these six names.
    fixture.installed("bin/busybox", "box");
    let applets = ["busybox", "cat", "sh"].map(|name| format!("{corpus}/{name}"));
    let shell_names = ["bin/sh", "bin/ash"].map(str::to_owned);
    for name in shell_names.iter().chain(&applets) {
        let name = fixture.path("box").join(name);
        fs::hard_link(fixture.path("box/bin/busybox"), name).unwrap();
    }
    // A file of the box's own in that directory is another file, and stays.
    fixture.installed(&format!("{corpus}/notes"), "box");
    let wanted = Tree::from([
        ("/bin/sh".into(), link("../usr/bin/psh")),
        ("/bin/ash".into(), link("../usr/bin/psh")),
        fixture.built("usr/bin/psh", "psh", "755"),
    ]);
    let paths = |only: &[String]| -> Vec<String> {
        let (live, left) = fixture.with(|live| {
            let (record, _) = live.record(&image("base")).unwrap();
            live.survey(&wanted, only, &record).unwrap()
        });
        let changes = select(&wanted, &live, &left, only, &Tree::new()).unwrap();
        changes.into_iter().map(|change| change.path).collect()
    };
    let shell = ["/bin/ash", "/bin/sh", "/usr/bin/psh"];
    assert_eq!(paths(&["sh".into(), "ash".into()]), shell);
    let mut gone = vec!["/bin/busybox".to_owned()];
    gone.extend(applets.iter().map(|name| format!("/{name}")));
    assert_eq!(paths(&[])[..3], shell);
    assert_eq!(paths(&[])[3..], gone);
    // Once the corpus is gone, /bin/busybox still goes, whatever file it is.
    for name in &applets {
        fs::remove_file(fixture.path("box").join(name)).unwrap();
    }
    fs::remove_file(fixture.path("box/bin/busybox")).unwrap();
    fixture.installed("bin/busybox", "another");
    assert_eq!(paths(&[])[3..], ["/bin/busybox"]);
    fs::remove_file(fixture.path("box/bin/busybox")).unwrap();
    symlink("../usr/bin/psh", fixture.path("box/bin/busybox")).unwrap();
    assert_eq!(paths(&[])[3..], ["/bin/busybox"]);
    // The sync records psh as current, so its other name comes too.
    assert_eq!(paths(&["sh".into()]), shell);
}

#[test]
fn a_whole_sync_takes_every_command_name_of_busybox_s_file() {
    let fixture = Fixture::new();
    let corpus = "usr/libexec/breenix/libc/bin";
    fs::create_dir_all(fixture.path("box").join(corpus)).unwrap();
    fixture.installed("bin/busybox", "box");
    // Names of BusyBox's own file outside its usual places: one it has no file for, a
    // hidden one, and a hidden one in the corpus.
    let hidden = format!("{corpus}/.ash");
    let links = ["usr/sbin/httpd", "sbin/.hidden", &hidden];
    for name in links {
        fs::hard_link(
            fixture.path("box/bin/busybox"),
            fixture.path("box").join(name),
        )
        .unwrap();
    }
    // A name the image installs elsewhere, a symbolic link to the hidden one.
    symlink(
        "../libexec/breenix/libc/bin/.ash",
        fixture.path("box/usr/bin/ash"),
    )
    .unwrap();
    // The same bytes in another file are not BusyBox's file, and stay.
    fixture.installed("usr/bin/copy", "box");
    let wanted = Tree::from([
        ("/bin/ash".into(), link("../usr/bin/psh")),
        fixture.built("usr/bin/psh", "psh", "755"),
    ]);
    let identity = |path: &Path| path.metadata().map(|file| (file.dev(), file.ino())).ok();
    let busybox = identity(&fixture.path("box/bin/busybox"));
    fixture.with(|live| {
        let paths = |only: &[String]| -> Vec<String> {
            let (record, _) = live.record(&image("base")).unwrap();
            let (found, left) = live.survey(&wanted, only, &record).unwrap();
            let changes = select(&wanted, &found, &left, only, &Tree::new()).unwrap();
            changes.into_iter().map(|change| change.path).collect()
        };
        assert_eq!(paths(&["ash".into()]), ["/bin/ash", "/usr/bin/psh"]);
        let everything = paths(&[]);
        assert_eq!(
            everything,
            [
                "/bin/ash",
                "/usr/bin/psh",
                "/bin/busybox",
                "/sbin/.hidden",
                "/usr/bin/ash",
                "/usr/libexec/breenix/libc/bin/.ash",
                "/usr/sbin/httpd"
            ]
        );
        let (record, _) = live.record(&image("base")).unwrap();
        let (found, left) = live.survey(&wanted, &[], &record).unwrap();
        let changes = select(&wanted, &found, &left, &[], &Tree::new()).unwrap();
        let (record, _) = live.record(&image("base")).unwrap();
        live.install(
            record,
            sync("next", "base", &[], changes),
            &fixture.path("built"),
            BTreeMap::new(),
        )
        .unwrap();
    });
    // No name in a command directory or the corpus leads to BusyBox's file any more.
    for directory in ["bin", "sbin", "usr/bin", "usr/sbin", corpus] {
        for entry in fs::read_dir(fixture.path("box").join(directory)).unwrap() {
            let path = entry.unwrap().path();
            assert_ne!(
                identity(&path),
                busybox,
                "{} is still BusyBox",
                path.display()
            );
        }
    }
    assert!(fixture.path("box/usr/bin/copy").exists());
}

#[test]
fn a_command_that_is_a_link_brings_the_file_it_runs() {
    let fixture = Fixture::new();
    let directory = entry(
        "directory",
        Node::Dir {
            mode: "755".into(),
            uid: fixture.uid,
            gid: fixture.gid,
        },
    );
    let bracket = "/usr/libexec/breenix/bracket";
    let wanted = Tree::from([
        ("/bin/[".into(), link("../usr/libexec/breenix/bracket")),
        ("/usr/libexec".into(), directory.clone()),
        ("/usr/libexec/breenix".into(), directory),
        fixture.built(&bracket[1..], "new", "755"),
        fixture.built("bin/cat", "new", "755"),
    ]);
    symlink("../usr/libexec/breenix/bracket", fixture.path("box/bin/[")).unwrap();
    let paths = || -> Vec<String> {
        let live = fixture.with(|live| live.inventory(&candidates(&wanted)).unwrap());
        let changes = select(
            &wanted,
            &live,
            &BTreeSet::new(),
            &["[".into()],
            &Tree::new(),
        )
        .unwrap();
        changes.into_iter().map(|change| change.path).collect()
    };
    // A box from before the directory existed gets that too.
    assert_eq!(paths(), ["/usr/libexec", "/usr/libexec/breenix", bracket]);
    fs::create_dir_all(fixture.path("box/usr/libexec/breenix")).unwrap();
    fixture.installed(&bracket[1..], "old");
    assert_eq!(paths(), [bracket]);
}

/// Sync the fixture to `wanted`, knowing what the recorded syncs put there.
fn sync_to(
    fixture: &Fixture,
    live: &Live<'_>,
    commit: &str,
    time: u64,
    wanted: &Tree,
) -> bsync::Result<Record> {
    sync_some(fixture, live, commit, time, wanted, &[])
}

/// A sync of the programs `only` names, or a whole one without any.
fn sync_some(
    fixture: &Fixture,
    live: &Live<'_>,
    commit: &str,
    time: u64,
    wanted: &Tree,
    only: &[&str],
) -> bsync::Result<Record> {
    let (mut record, stopped) = live.record(&image("base")).unwrap();
    if stopped {
        live.reached(&mut record)?;
    }
    let mut next = sync(commit, "", only, Vec::new());
    let (found, left) = live.survey(wanted, &next.only, &record).unwrap();
    let placed = placed(&record, &found);
    next.changes = select(wanted, &found, &left, &next.only, &placed).unwrap();
    live.keep(&mut next.changes)?;
    next.previous_commit = record.commit.clone();
    next.time_unix_ms = time;
    live.install(record, next, &fixture.path("built"), BTreeMap::new())
}

/// The last sync's folder of retired files, when all is on one mount.
fn folder(fixture: &Fixture, record: &Record) -> PathBuf {
    let name = record.syncs.last().unwrap().retired_name();
    fixture.path("box/var/lib/breenix/retired").join(name)
}

/// The paths that the last sync retired. Each is in the sync's folder, and no longer in its place.
fn retired(fixture: &Fixture, record: &Record) -> Vec<String> {
    let sync = record.syncs.last().unwrap();
    let gone = sync.changes.iter().filter(|change| change.new.is_none());
    let paths: Vec<_> = gone.map(|change| change.path.clone()).collect();
    let folder = folder(fixture, record);
    assert_eq!(folder.exists(), !paths.is_empty());
    for path in &paths {
        let there = fixture.path("box").join(&path[1..]);
        assert!(there.symlink_metadata().is_err(), "{path}");
        assert!(folder.join(&path[1..]).symlink_metadata().is_ok(), "{path}");
    }
    paths
}

#[test]
fn a_whole_sync_retires_only_its_own_files_where_the_commit_has_nothing_now() {
    let fixture = Fixture::new();
    for directory in ["etc", "usr/libexec/breenix", "usr/share/fonts", "lib"] {
        fs::create_dir_all(fixture.path("box").join(directory)).unwrap();
    }
    let built = |path: &str| fixture.built(path, path.rsplit('/').next().unwrap(), "755");
    let at = |path: &str| fixture.path("box/usr/bin").join(path);
    fixture.with(|live| {
        // teapot is the box's already, so no sync puts it there.
        fixture.installed("usr/bin/teapot", "teapot");
        let first = Tree::from([
            built("lib/libc.so"),
            built("usr/bin/changed"),
            built("usr/bin/copied"),
            built("usr/bin/gone"),
            built("usr/bin/linked"),
            built("usr/bin/moved"),
            built("usr/bin/opened"),
            built("usr/bin/stays"),
            built("usr/bin/teapot"),
            built("usr/share/fonts/old.ttf"),
            ("/usr/bin/alias".into(), link("moved")),
            ("/usr/bin/turned".into(), link("moved")),
        ]);
        sync_to(&fixture, live, "first", 1, &first).unwrap();
        // A sync of one program can be of a Wonderland that no Breenix commit has.
        let wonder = Tree::from([built("usr/bin/wonder")]);
        sync_some(&fixture, live, "first", 2, &wonder, &["wonder"]).unwrap();
        // What a person does to files, some with a sync's own bytes, and some at its names.
        fs::rename(at("copied"), at("copy")).unwrap();
        fs::copy(at("copy"), at("copied")).unwrap();
        fs::write(at("changed"), "Changed").unwrap();
        fs::set_permissions(at("opened"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::remove_file(at("linked")).unwrap();
        symlink("stays", at("linked")).unwrap();
        fs::remove_file(at("turned")).unwrap();
        symlink("mine", at("turned")).unwrap();
        fixture.installed("usr/bin/mine", "mine");
        symlink("teapot", at("nginx")).unwrap();
        fs::hard_link(at("moved"), at("second-name")).unwrap();

        let second = Tree::from([built("usr/libexec/breenix/moved"), built("usr/bin/stays")]);
        let record = sync_to(&fixture, live, "second", 3, &second).unwrap();
        let gone = ["/usr/bin/alias", "/usr/bin/gone", "/usr/bin/moved"];
        assert_eq!(retired(&fixture, &record), gone);
        let stays = [
            "usr/bin/",
            "usr/bin/changed 755 Changed",
            "usr/bin/copied 755 copied",
            "usr/bin/copy 755 copied",
            "usr/bin/linked -> stays",
            "usr/bin/mine 755 mine",
            "usr/bin/nginx -> teapot",
            "usr/bin/opened 700 opened",
            "usr/bin/second-name 755 moved",
            "usr/bin/stays 755 stays",
            "usr/bin/teapot 755 teapot",
            "usr/bin/turned -> mine",
            "usr/bin/wonder 755 wonder",
            "usr/lib/",
            "usr/libexec/",
            "usr/libexec/breenix/",
            "usr/libexec/breenix/moved 755 moved",
            "usr/sbin/",
            "usr/share/",
            "usr/share/fonts/",
            "usr/share/fonts/old.ttf 755 old.ttf",
        ];
        assert_eq!(fixture.contents(), stays);
        assert!(fixture.path("box/lib/libc.so").exists());

        // One mv brings a file back. It is the person's then, though it is the very same file.
        let folder = folder(&fixture, &record);
        fs::rename(folder.join("usr/bin/gone"), at("gone")).unwrap();
        let nothing_new = sync_to(&fixture, live, "third", 4, &second).unwrap();
        assert_eq!(nothing_new.syncs.last().unwrap().changes, []);
        // A sync of one program retires nothing else, and the next whole one takes what is left.
        let named = Tree::from([built("usr/bin/other")]);
        sync_some(&fixture, live, "third", 5, &named, &["other"]).unwrap();
        assert!(at("stays").exists());
        // The person's link still needs one, until it goes.
        let record = sync_to(&fixture, live, "fourth", 6, &named).unwrap();
        assert_eq!(
            retired(&fixture, &record),
            ["/usr/libexec/breenix/moved"]
        );
        assert!(at("stays").exists());
        fs::remove_file(at("linked")).unwrap();
        let record = sync_to(&fixture, live, "fifth", 7, &named).unwrap();
        assert_eq!(retired(&fixture, &record), ["/usr/bin/stays"]);
    });
}

#[test]
fn a_sync_leaves_what_the_box_uses() {
    let fixture = Fixture::new();
    for directory in ["etc/cron.d", "opt", "usr/local/bin", "usr/share/zone", "usr/share/theme"] {
        fs::create_dir_all(fixture.path("box").join(directory)).unwrap();
    }
    let built = |path: &str| fixture.built(path, path, "755");
    let at = |path: &str| fixture.path("box").join(path);
    let link_at = |path: &str, target: &str| symlink(target, at(path)).unwrap();
    fixture.with(|live| {
        let mut first = Tree::from([
            built("usr/bin/nano"),
            built("usr/bin/bash"),
            built("usr/bin/daemon"),
            built("usr/bin/unused"),
            built("usr/lib/os-release"),
            built("usr/share/theme/icon"),
            built("usr/share/zone/UTC"),
            ("/bin/nano".into(), link("../usr/bin/nano")),
        ]);
        sync_to(&fixture, live, "first", 1, &first).unwrap();
        // A chain of links, one with the same name in two places, and one through a folder.
        link_at("usr/local/bin/editor", "/bin/nano");
        link_at("etc/os-release", "../usr/lib/os-release");
        link_at("opt/theme", "/usr/share/theme");
        fs::write(at("etc/passwd"), "me:x:1:1::/home/me:/usr/bin/bash\n").unwrap();
        fs::write(at("etc/cron.d/mine"), "* * * * * root /usr/bin/daemon -x\n").unwrap();
        // The folder is at another place now, on the same file system, and a link is in its place.
        fs::rename(at("usr/share/zone"), at("opt/zone")).unwrap();
        link_at("usr/share/zone", "../../opt/zone");

        let second = Tree::from([built("usr/bin/other")]);
        let record = sync_to(&fixture, live, "second", 2, &second).unwrap();
        assert_eq!(retired(&fixture, &record), ["/usr/bin/unused"]);
        assert!(at("opt/zone/UTC").exists());

        // Without those uses, the next whole sync retires them, but nothing through the link.
        for path in ["usr/local/bin/editor", "etc/os-release", "opt/theme"] {
            fs::remove_file(at(path)).unwrap();
        }
        fs::remove_dir_all(at("etc")).unwrap();
        fs::create_dir(at("etc")).unwrap();
        let record = sync_to(&fixture, live, "third", 3, &second).unwrap();
        first.remove("/usr/bin/unused");
        first.remove("/usr/share/zone/UTC");
        let left: Vec<_> = first.into_keys().collect();
        assert_eq!(retired(&fixture, &record), left);
        assert!(at("opt/zone/UTC").exists());

        // A sync of one program that has moved leaves the old copy that an account logs in to.
        let shell = Tree::from([built("bin/sh2")]);
        sync_some(&fixture, live, "third", 4, &shell, &["sh2"]).unwrap();
        fs::write(at("etc/shells"), "/bin/sh2\n").unwrap();
        let shell = Tree::from([built("usr/bin/sh2")]);
        sync_some(&fixture, live, "third", 5, &shell, &["sh2"]).unwrap();
        assert!(at("bin/sh2").exists() && at("usr/bin/sh2").exists());
        // What cannot be read could name anything.
        fixture.first("grep", "exit 2");
        sync_to(&fixture, live, "fourth", 6, &second).unwrap();
        assert!(at("bin/sh2").exists() && at("usr/bin/sh2").exists());
    });
}

#[test]
fn the_way_of_a_path_goes_through_every_link() {
    let links = [
        ("/bin/nano", "../usr/bin/nano"),
        ("/etc/zone", "/opt/zones/./here/../UTC"),
        ("/opt/zones", "../usr/share/zone"),
        ("/etc/loop", "loop"),
    ];
    let links = links.map(|(path, target)| (path.to_owned(), target.to_owned()));
    let links = BTreeMap::from(links);
    assert_eq!(way(&links, "/usr/bin/cat"), ["/usr/bin/cat"]);
    assert_eq!(way(&links, "/bin/nano"), ["/bin/nano", "/usr/bin/nano"]);
    let zone = ["/etc/zone", "/opt/zones", "/usr/share/zone/UTC"];
    assert_eq!(way(&links, "/etc/zone"), zone);
    assert!(way(&links, "/etc/loop").iter().all(|on| on == "/etc/loop"));
}

#[test]
fn a_last_edit_is_retired_with_its_file_and_no_sync_removes_a_folder() {
    let fixture = Fixture::new();
    let tool = |name: &str| fixture.built(&format!("usr/bin/{name}"), name, "755");
    fixture.with(|live| {
        // Each sync has one tool, and retires the one before it.
        let mut time = 0;
        let mut next = |name: &str| -> PathBuf {
            time += 1000;
            let record = sync_to(&fixture, live, name, time, &Tree::from([tool(name)])).unwrap();
            folder(&fixture, &record)
        };
        next("a");
        // The edit comes after the last look at the file, and before the rename.
        let edited = fixture.path("box/usr/bin/a").display().to_string();
        fixture.once_before("usr/bin/a", &format!("printf ' edited' >> '{edited}'"));
        let mut folders = Vec::from(["b", "c", "d"].map(&mut next));
        assert!(folders[0].ends_with("19700101T000002Z-b"));
        let edited = fs::read_to_string(folders[0].join("usr/bin/a")).unwrap();
        assert_eq!(edited, "a edited");
        assert_eq!(live.many_retired().unwrap(), None);
        folders.push(next("e"));
        let many = live.many_retired().unwrap().unwrap();
        assert!(many.starts_with("4 folders of retired files in /var/lib/breenix/retired hold "), "{many}");
        assert!(many.ends_with(" MB. This removes them all: sudo rm -rf /var/lib/breenix/retired"), "{many}");
        assert!(folders.iter().all(|folder| folder.exists()));
    });
}

#[test]
fn a_file_stays_when_its_rename_fails_or_the_place_for_it_is_not_the_sync_s() {
    let fixture = Fixture::new();
    let at = |path: &str| fixture.path("box").join(path);
    let built = |path: &str| fixture.built(path, path, "755");
    fixture.with(|live| {
        let first = Tree::from([built("usr/bin/a"), built("usr/bin/b"), built("usr/bin/c")]);
        let second = Tree::from([built("usr/bin/other")]);
        sync_to(&fixture, live, "first", 1000, &first).unwrap();
        // A folder that others can enter, and a link.
        let shelter = at("var/lib/breenix/retired");
        fs::create_dir_all(&shelter).unwrap();
        fs::set_permissions(&shelter, fs::Permissions::from_mode(0o755)).unwrap();
        let record = sync_to(&fixture, live, "second", 2000, &second).unwrap();
        assert!(record.syncs.last().unwrap().changes.iter().all(|change| change.new.is_some()));
        fs::set_permissions(&shelter, fs::Permissions::from_mode(0o700)).unwrap();
        fs::rename(&shelter, at("var/mine")).unwrap();
        symlink("../../mine", &shelter).unwrap();
        sync_to(&fixture, live, "second", 3000, &second).unwrap();
        assert!(["a", "b", "c"].iter().all(|name| at("usr/bin").join(name).exists()));
        assert_eq!(fs::read_dir(at("var/mine")).unwrap().count(), 0);
        fs::remove_file(&shelter).unwrap();

        // One rename fails. The others go on, and the next sync still knows the file.
        let mv = fixture.first("mv", "case \" $* \" in *' ./b '*) echo busy >&2; exit 1 ;; esac");
        let record = sync_to(&fixture, live, "second", 4000, &second).unwrap();
        assert_eq!(retired(&fixture, &record), ["/usr/bin/a", "/usr/bin/c"]);
        fs::write(fixture.path("tools/mv"), mv).unwrap();
        let record = sync_to(&fixture, live, "second", 5000, &second).unwrap();
        assert_eq!(retired(&fixture, &record), ["/usr/bin/b"]);
    });
}

#[test]
fn a_sync_that_ends_between_two_renames_loses_nothing() {
    let fixture = Fixture::new();
    let built = |path: &str| fixture.built(path, path, "755");
    fixture.with(|live| {
        let first = Tree::from([built("usr/bin/a"), built("usr/sbin/b")]);
        let second = Tree::from([built("usr/bin/other")]);
        sync_to(&fixture, live, "first", 1000, &first).unwrap();
        // The shell on the box is killed before it moves the second file.
        let mkdir = fixture.path("tools/mkdir");
        fs::write(
            &mkdir,
            "#!/bin/sh\ncase \"$*\" in *retired/*/usr/sbin) \n\
             for shell in $PPID $(ps -o ppid= -p $PPID); do\n\
             case $(ps -o command= -p $shell) in *'/sh -s') kill -9 $shell ;; esac\ndone\nexit 1 ;; esac\nexec /bin/mkdir \"$@\"\n",
        )
        .unwrap();
        fs::set_permissions(&mkdir, fs::Permissions::from_mode(0o755)).unwrap();
        sync_to(&fixture, live, "second", 2000, &second).unwrap_err();
        fs::remove_file(mkdir).unwrap();
        let shelter = fixture.path("box/var/lib/breenix/retired");
        let a = shelter.join("19700101T000002Z-second/usr/bin/a");
        assert_eq!(fs::read_to_string(&a).unwrap(), "usr/bin/a");
        assert!(!fixture.path("box/usr/bin/a").exists());
        assert!(fixture.path("box/usr/sbin/b").exists());
        let record = sync_to(&fixture, live, "second", 3000, &second).unwrap();
        assert_eq!(retired(&fixture, &record), ["/usr/sbin/b"]);
        assert!(a.exists());
    });
}

/// A file system of its own at a folder, until the test ends.
struct Mount(PathBuf);

impl Mount {
    fn new(folder: &Path, image: &Path) -> Self {
        let run = |arguments: &[&str]| {
            let done = Command::new("/usr/bin/hdiutil").args(arguments).output().unwrap();
            assert!(done.status.success(), "{arguments:?}: {}", String::from_utf8_lossy(&done.stderr));
        };
        fs::create_dir_all(folder).unwrap();
        let (at, image) = (folder.to_str().unwrap(), image.to_str().unwrap());
        run(&["create", "-size", "20m", "-fs", "APFS", "-volname", "retired", image]);
        run(&["attach", "-nobrowse", "-owners", "on", "-mountpoint", at, image]);
        Self(folder.to_owned())
    }
}

impl Drop for Mount {
    fn drop(&mut self) {
        let _ = Command::new("/usr/bin/hdiutil").args(["detach", "-force"]).arg(&self.0).output();
    }
}

#[test]
fn each_mount_has_its_own_place_for_retired_files() {
    let fixture = Fixture::new();
    let at = |path: &str| fixture.path("box").join(path);
    let _usr = Mount::new(&at("usr"), &fixture.path("usr.dmg"));
    let _home = Mount::new(&at("home"), &fixture.path("home.dmg"));
    for folder in ["etc", "usr/bin", "usr/lib", "usr/sbin", "home/me/.local/bin", "home/me/bin", "home/me/work"] {
        fs::create_dir_all(at(folder)).unwrap();
    }
    assert_ne!(at("var").metadata().unwrap().dev(), at("usr").metadata().unwrap().dev());
    fs::write(at("etc/passwd"), "daemon:x:1:1::/:/bin/no\nme:x:1:1::/home/me:/bin/no\n").unwrap();
    let built = |path: &str, mode: &str| fixture.built(path, path, mode);
    fixture.with(|live| {
        let first = Tree::from([
            built("usr/bin/edited", "755"),
            built("usr/bin/far", "755"),
            built("usr/bin/gone", "4711"),
            built("usr/bin/nano", "755"),
            built("usr/bin/view", "755"),
            ("/usr/bin/alias".into(), link("gone")),
        ]);
        sync_to(&fixture, live, "first", 1000, &first).unwrap();
        // Links in a home's folders of programs count, and others do not.
        symlink("/usr/bin/nano", at("home/me/.local/bin/editor")).unwrap();
        symlink("../../../usr/bin/view", at("home/me/bin/v")).unwrap();
        symlink("/usr/bin/far", at("home/me/work/far")).unwrap();
        fs::hard_link(at("usr/bin/gone"), at("usr/bin/second-name")).unwrap();
        let was = at("usr/bin/gone").metadata().unwrap();
        let edited = at("usr/bin/edited").display().to_string();
        fixture.once_before("usr/bin/edited", &format!("printf ' edited' >> '{edited}'"));

        let second = Tree::from([built("usr/bin/other", "755")]);
        let record = sync_to(&fixture, live, "second", 2000, &second).unwrap();
        let shelter = at("usr/.breenix-retired");
        let folder = shelter.join(record.syncs.last().unwrap().retired_name());
        let mut names: Vec<_> = fs::read_dir(folder.join("usr/bin")).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, ["alias", "edited", "far", "gone"]);
        assert!(at("usr/bin/nano").exists() && at("usr/bin/view").exists());
        assert_eq!(fs::read_to_string(folder.join("usr/bin/edited")).unwrap(), "usr/bin/edited edited");
        // It is the same file, with its other name, and nobody else can reach the set-ID program.
        let now = folder.join("usr/bin/gone").metadata().unwrap();
        assert_eq!((now.ino(), now.mode(), now.nlink(), now.mtime()), (was.ino(), was.mode(), 2, was.mtime()));
        for closed in [&shelter, &folder] {
            assert_eq!(closed.metadata().unwrap().mode() & 0o7777, 0o700);
        }
        assert!(!at("var/lib/breenix/retired").exists());

        // A new file at the name in the last moment stays there, and the sync stops.
        fs::remove_file(at("home/me/bin/v")).unwrap();
        fs::remove_dir(fixture.path("ran")).unwrap();
        let view = at("usr/bin/view").display().to_string();
        fixture.once_before("usr/bin/view", &format!("printf new > '{view}.new'; /bin/mv '{view}.new' '{view}'"));
        let error = sync_to(&fixture, live, "third", 3000, &second).unwrap_err();
        assert!(error.to_string().contains("changed on the box during the sync"), "{error}");
        assert_eq!(fs::read_to_string(&view).unwrap(), "new");
        sync_to(&fixture, live, "third", 4000, &second).unwrap();
        assert_eq!(fs::read_to_string(&view).unwrap(), "new");
    });
}

#[test]
fn a_time_in_utc() {
    assert_eq!(utc(0), "19700101T000000Z");
    assert_eq!(utc(951_782_399), "20000228T235959Z");
    assert_eq!(utc(951_782_400), "20000229T000000Z");
    assert_eq!(utc(1_798_528_743), "20261229T071903Z");
}

#[test]
fn a_replacement_that_a_stopped_sync_did_not_reach_still_moves() {
    let fixture = Fixture::new();
    fixture.installed("bin/cat", "old cat");
    let first = Tree::from([fixture.built("usr/bin/tool", "one", "755")]);
    fixture.with(|live| {
        sync_to(&fixture, live, "first", 1, &first).unwrap();
        // /bin/cat comes before /usr/bin/tool, so its failure leaves the first tool there.
        let second = Tree::from([
            fixture.built("bin/cat", "new cat", "755"),
            fixture.built("usr/bin/tool", "two", "755"),
        ]);
        let mv = fixture.first("mv", "case $3 in */bin/cat) exit 1 ;; esac");
        sync_to(&fixture, live, "second", 2, &second).unwrap_err();
        fs::write(fixture.path("tools/mv"), mv).unwrap();
        let tool = fs::read_to_string(fixture.path("box/usr/bin/tool")).unwrap();
        assert_eq!(tool, "one");

        let third = Tree::from([
            fixture.built("bin/cat", "new cat", "755"),
            fixture.built("bin/tool", "three", "755"),
        ]);
        sync_to(&fixture, live, "third", 3, &third).unwrap();
        assert_eq!(
            fixture.contents(),
            [
                "bin/cat 755 new cat",
                "bin/tool 755 three",
                "usr/bin/",
                "usr/lib/",
                "usr/sbin/",
            ]
        );
    });
}

#[test]
fn a_sync_can_add_a_directory_beside_its_stage() {
    let fixture = Fixture::new();
    let node = Node::Dir {
        mode: "755".into(),
        uid: fixture.uid,
        gid: fixture.gid,
    };
    let wanted = Tree::from([
        ("/usr/lib/sysctl.d".into(), entry("directory", node)),
        fixture.built("usr/lib/sysctl.d/50.conf", "setting", "644"),
    ]);
    install(&fixture, &wanted).unwrap();
    let names = fs::read_dir(fixture.path("box/usr/lib")).unwrap();
    let names: Vec<_> = names.map(|entry| entry.unwrap().file_name()).collect();
    assert_eq!(names, ["sysctl.d"]);
    let text = fs::read_to_string(fixture.path("box/usr/lib/sysctl.d/50.conf")).unwrap();
    assert_eq!(text, "setting");
}

#[test]
fn a_sync_that_stopped_is_finished_by_the_next_one() {
    let fixture = Fixture::new();
    fixture.installed("bin/cat", "old cat");
    fixture.installed("bin/sh", "old sh");
    let first = Tree::from([fixture.built("usr/bin/tar", "tar", "755")]);
    let wanted = Tree::from([
        fixture.built("bin/cat", "new cat", "755"),
        fixture.built("bin/sh", "new sh", "755"),
        fixture.built("bin/tar", "tar", "755"),
    ]);
    fixture.with(|live| {
        let install =
            |commit: &str, time: u64, wanted: &Tree| sync_to(&fixture, live, commit, time, wanted);
        let shown = || {
            let (record, stopped) = live.record(&image("base")).unwrap();
            status(&record, stopped, &[])
        };
        install("first", 1, &first).unwrap();
        let original = fixture.contents();

        // An upload that fails changes nothing and leaves nothing behind.
        let tar = fixture.first("tar", "exit 1");
        install("next", 2, &wanted).unwrap_err();
        fs::write(fixture.path("tools/tar"), tar).unwrap();
        assert_eq!(fixture.contents(), original);
        assert!(shown()["interrupted"].is_null());

        // /bin/sh is renamed after /bin/cat. Its failure stops the sync between the two,
        // and a lost connection leaves the sync's directory on the box.
        let mv = fixture.first("mv", "case $3 in */bin/sh) exit 1 ;; esac");
        let rmdir = fixture.path("tools/rmdir");
        fs::write(&rmdir, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&rmdir, fs::Permissions::from_mode(0o755)).unwrap();
        install("next", 3000, &wanted).unwrap_err();
        fs::write(fixture.path("tools/mv"), mv).unwrap();
        fs::remove_file(rmdir).unwrap();
        let text = |path: &str| fs::read_to_string(fixture.path("box").join(path)).unwrap();
        assert_eq!([text("bin/cat"), text("bin/sh")], ["new cat", "old sh"]);
        assert!(fixture.path("box/usr/lib/.userland-sync-3000").exists());
        assert_eq!(shown()["commit"], "first");
        assert_eq!(shown()["sync"]["commit"], "first");
        assert_eq!(shown()["interrupted"]["commit"], "next");

        // The next sync still knows /usr/bin/tar as the first one's.
        install("next", 4000, &wanted).unwrap();
        assert_eq!(
            fixture.contents(),
            [
                "bin/cat 755 new cat",
                "bin/sh 755 new sh",
                "bin/tar 755 tar",
                "usr/bin/",
                "usr/lib/",
                "usr/sbin/",
            ]
        );
        assert_eq!(shown()["commit"], "next");
        assert!(shown()["interrupted"].is_null());
    });
}

/// Records from before syncs stopped keeping the files they replaced have two more fields.
#[test]
fn a_record_of_an_older_sync_is_read() {
    let fixture = Fixture::new();
    let text = r#"{
  "image": {"commit": "base", "root": "volume"},
  "commit": "next",
  "syncs": [{
    "commit": "next",
    "previousCommit": "before",
    "timeUnixMs": 1,
    "only": [],
    "kept": true,
    "directoryInode": "2:34",
    "changes": [{
      "name": "cat",
      "path": "/bin/cat",
      "old": null,
      "new": {"inode": "2:35", "kind": "link", "target": "tac"}
    }]
  }]
}"#;
    for (name, commit) in [("json", "next"), ("next", "before")] {
        let path = format!("box/var/lib/btest/userland-sync.{name}");
        fs::write(fixture.path(&path), text).unwrap();
        let (record, stopped) = fixture.with(|live| live.record(&image("base")).unwrap());
        let found = (record.commit.as_deref(), stopped);
        assert_eq!(found, (Some(commit), name == "next"));
        assert_eq!(
            record.syncs[0].changes[0].new.as_ref().unwrap().inode,
            "2:35"
        );
    }
}

#[test]
fn a_file_created_during_the_upload_is_not_replaced() {
    let fixture = Fixture::new();
    let wanted = Tree::from([fixture.built("bin/tool", "ours", "755")]);
    let theirs = fixture.path("box/bin/tool");
    fixture.first("tar", &format!("echo theirs > '{}'", theirs.display()));
    install(&fixture, &wanted).unwrap_err();
    assert_eq!(fs::read_to_string(theirs).unwrap(), "theirs\n");
}

#[test]
fn a_name_that_is_not_utf8_is_a_second_name_of_its_file() {
    let files = tempfile::tempdir().unwrap();
    let path = |name: &str| files.path().join(name);
    for directory in ["bin", "sbin", "usr"] {
        fs::create_dir_all(path(directory)).unwrap();
    }
    fs::write(path("usr/child_test"), "child").unwrap();
    // As scripts/install-layout.sh does: a hard link that APFS cannot hold.
    let file = path("usr/child_test").display().to_string();
    let owners = [format!("link\t{file}\t{file}").as_bytes(), b"\xff\n"].concat();
    let tree = layout_tree(files.path(), &owners).unwrap();
    let found: Vec<_> = tree
        .iter()
        .filter(|(path, _)| path.starts_with("/usr/child_test"))
        .collect();
    let [(plain, node), (other, same)] = found[..] else {
        panic!("{found:?}");
    };
    assert_eq!((plain.as_str(), node), ("/usr/child_test", same));
    assert_eq!(name_bytes(other), b"/usr/child_test\xff");
    // A UTF-8 name is itself, unless it holds a character that stands for a byte.
    assert_eq!(name_text("caf\u{e9}".as_bytes()), "caf\u{e9}");
    let private = "\u{e0ff}".as_bytes();
    assert_eq!(name_bytes(&name_text(private)), private);
    assert_eq!(fs::read_to_string(path(&other[1..])).unwrap(), "child");
}

#[test]
fn a_file_is_not_put_over_a_directory() {
    let node = |mode: &str| Node::Dir {
        mode: mode.into(),
        uid: 0,
        gid: 0,
    };
    let file = Node::File {
        sha256: "x".into(),
        size: 1,
        mode: "755".into(),
        uid: 0,
        gid: 0,
    };
    let wanted = Tree::from([("/bin/cat".into(), entry("1", file))]);
    let live = Tree::from([("/bin/cat".into(), entry("2", node("755")))]);
    let error = select(&wanted, &live, &BTreeSet::new(), &[], &Tree::new())
        .unwrap_err()
        .to_string();
    assert_eq!(error, "/bin/cat on the box has another file type");
}

/// Install `wanted` on the fixture.
fn install(fixture: &Fixture, wanted: &Tree) -> bsync::Result<Record> {
    fixture.with(|live| {
        let (record, _) = live.record(&image("base")).unwrap();
        let (found, left) = live.survey(wanted, &[], &record).unwrap();
        let changes = select(wanted, &found, &left, &[], &Tree::new()).unwrap();
        assert!(!changes.is_empty());
        let next = sync("next", "base", &[], changes);
        live.install(record, next, &fixture.path("built"), BTreeMap::new())
    })
}

#[test]
fn new_files_wait_beside_the_programs_and_only_records_go_to_var() {
    let fixture = Fixture::new();
    fixture.installed("bin/cat", "old");
    let wanted = Tree::from([fixture.built("bin/cat", "new", "755")]);
    let log = fixture.path("log");
    // /var is another mount, as on a persistent install, so no link or rename leaves it.
    let var = fixture.path("box/var").display().to_string();
    for name in ["ln", "mv"] {
        fixture.first(
            name,
            &format!("case $2:$3 in '{var}'/*:'{var}'/*) ;; '{var}'/*|*:'{var}'/*) exit 1 ;; esac"),
        );
    }
    for name in ["bput", "ln", "mkdir", "mv", "rm", "rmdir", "tar"] {
        let tool = fixture.path("tools").join(name);
        let real = if tool.exists() {
            fs::rename(&tool, fixture.path(name)).unwrap();
            fixture.path(name).display().to_string()
        } else {
            format!("/bin/{name}")
        };
        let text = format!(
            "#!/bin/sh\nprintf '{name} %s\\n' \"$@\" >> '{}'\nexec '{real}' \"$@\"\n",
            log.display()
        );
        fs::write(&tool, text).unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    }
    install(&fixture, &wanted).unwrap();
    let log = fs::read_to_string(log).unwrap();
    let named = |tool: &str, directory: &str| -> BTreeSet<String> {
        let directory = fixture.path("box").join(directory).display().to_string();
        log.lines()
            .filter_map(|line| line.split_once(' '))
            .filter(|(name, _)| tool.is_empty() || *name == tool)
            .filter_map(|(_, argument)| argument.strip_prefix(&directory))
            .map(str::to_owned)
            .collect()
    };
    let names = |names: &[&str]| -> BTreeSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    };
    // The test link is the only other name in a live directory, and it is gone again.
    assert_eq!(
        named("", "bin"),
        names(&["/.userland-sync-1-probe", "/cat"])
    );
    assert_eq!(fixture.contents()[0], "bin/cat 755 new");
    assert_eq!(
        fixture.contents()[1..],
        ["usr/bin/", "usr/lib/", "usr/sbin/"]
    );
    assert_eq!(named("tar", "usr/lib"), names(&["/.userland-sync-1"]));
    assert_eq!(
        named("bput", "var/lib/btest"),
        names(&["/userland-sync.json", "/userland-sync.next"])
    );
    let state = fs::read_dir(fixture.path("box/var/lib/btest")).unwrap();
    let state: Vec<_> = state.map(|entry| entry.unwrap().file_name()).collect();
    assert_eq!(state, ["userland-sync.json"]);
}

#[test]
fn a_directory_on_another_mount_is_refused_before_any_change() {
    let fixture = Fixture::new();
    fixture.installed("bin/cat", "old");
    let original = fixture.contents();
    let wanted = Tree::from([
        fixture.built("bin/cat", "new", "755"),
        fixture.built("usr/bin/tool", "new", "755"),
    ]);
    let other = fixture.path("box/usr/bin").display().to_string();
    fixture.first("ln", &format!("case $3 in '{other}'/*) exit 1 ;; esac"));
    let error = install(&fixture, &wanted).unwrap_err().to_string();
    assert!(error.contains("usr/bin cannot take files from"), "{error}");
    assert_eq!(fixture.contents(), original);
    assert!(!fixture.with(|live| live.record(&image("base")).unwrap().1));
}

#[test]
fn a_link_to_a_directory_is_replaced_and_not_followed() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.path("box/local")).unwrap();
    fs::write(fixture.path("box/local/new-0"), "mine").unwrap();
    symlink("../local", fixture.path("box/bin/cat")).unwrap();
    let wanted = Tree::from([fixture.built("bin/cat", "new", "755")]);
    install(&fixture, &wanted).unwrap();
    let local = fixture.path("box/local");
    assert_eq!(fs::read_dir(&local).unwrap().count(), 1);
    assert_eq!(fs::read_to_string(local.join("new-0")).unwrap(), "mine");
    assert_eq!(fixture.contents()[0], "bin/cat 755 new");
}

/// From the stage in /usr/lib the link leads to the very file that it replaces,
/// and mv(1) moves no file onto itself.
#[test]
fn a_link_replaces_a_file_that_it_leads_to_from_the_stage() {
    let fixture = Fixture::new();
    fixture.installed("usr/sbin/tool", "old");
    let wanted = Tree::from([
        fixture.built("sbin/tool", "new", "755"),
        ("/usr/sbin/tool".to_owned(), link("../../sbin/tool")),
    ]);
    install(&fixture, &wanted).unwrap();
    let path = fixture.path("box/usr/sbin/tool");
    assert_eq!(fs::read_link(&path).unwrap(), Path::new("../../sbin/tool"));
    assert_eq!(fs::read_to_string(&path).unwrap(), "new");
}

/// A fixture with another owner's file, and the command that puts it over /bin/tool.
fn other_owner() -> (Fixture, String) {
    let fixture = Fixture::new();
    fs::write(fixture.path("mine"), "mine").unwrap();
    let (from, to) = (fixture.path("mine"), fixture.path("box/bin/tool"));
    let text = format!("/bin/mv -f '{}' '{}'", from.display(), to.display());
    (fixture, text)
}

fn other_owners_file_is_intact(fixture: &Fixture) {
    assert!(fixture.path("ran").exists());
    let path = fixture.path("box/bin/tool");
    assert_eq!(fs::read_to_string(&path).unwrap(), "mine");
    assert_eq!(path.metadata().unwrap().nlink(), 1);
}

#[test]
fn a_new_command_never_replaces_a_name_taken_at_the_last_moment() {
    let (fixture, other) = other_owner();
    let wanted = Tree::from([fixture.built("bin/tool", "ours", "755")]);
    fixture.once_before("bin/tool", &other);
    install(&fixture, &wanted).unwrap_err();
    other_owners_file_is_intact(&fixture);
}

#[test]
fn a_moved_command_s_old_name_is_not_removed_if_it_is_taken_at_the_last_moment() {
    let (fixture, other) = other_owner();
    fixture.installed("bin/tool", "ours");
    let wanted = Tree::from([fixture.built("usr/bin/tool", "ours", "755")]);
    fixture.with(|live| {
        let found = live.inventory(&candidates(&wanted)).unwrap();
        let changes = select(&wanted, &found, &BTreeSet::new(), &[], &found).unwrap();
        assert!(changes.iter().any(|change| change.new.is_none()));
        let (record, _) = live.record(&image("base")).unwrap();
        fixture.once_before("bin/tool", &other);
        let next = sync("next", "base", &[], changes);
        live.install(record, next, &fixture.path("built"), BTreeMap::new())
            .unwrap_err();
    });
    other_owners_file_is_intact(&fixture);
}

#[test]
fn a_whole_sync_joins_links_that_a_selective_one_split() {
    let fixture = Fixture::new();
    fixture.installed("bin/ash", "old box");
    fs::hard_link(fixture.path("box/bin/ash"), fixture.path("box/bin/sh")).unwrap();
    let mut sh = fixture.built("bin/sh", "new box", "755");
    sh.1.inode = "bin/ash".into();
    let wanted = Tree::from([fixture.built("bin/ash", "new box", "755"), sh]);
    let inodes = || ["bin/ash", "bin/sh"].map(|path| fixture.inode(path));
    fixture.with(|live| {
        let changes = |only: &[String]| {
            let found = live.inventory(wanted.keys()).unwrap();
            select(&wanted, &found, &BTreeSet::new(), only, &Tree::new()).unwrap()
        };
        let install = |time: u64, only: &[&str]| {
            let names: Vec<_> = only.iter().map(|name| name.to_string()).collect();
            let mut next = sync("next", "base", only, changes(&names));
            next.time_unix_ms = time;
            let (record, _) = live.record(&image("base")).unwrap();
            live.install(record, next, &fixture.path("built"), BTreeMap::new())
                .unwrap();
        };
        install(1, &["ash"]);
        let split = inodes();
        assert_ne!(split[0], split[1]);
        install(2, &[]);
        assert_eq!(inodes()[0], inodes()[1]);
        assert_eq!(changes(&[]), []);
    });
}

/// So a sync with a new directory reaches a machine whose chown fails.
#[test]
fn a_directory_of_root_needs_no_chown() {
    assert_eq!(make_directory("d", "755", 0, 0), "mkdir d\nchmod 755 d\n");
    assert_eq!(
        make_directory("d", "750", 0, 10),
        "mkdir d\nchown 0:10 d\nchmod 750 d\n"
    );
}

#[test]
fn a_whole_sync_brings_the_defaults_into_etc_and_reads_what_stays() {
    let fixture = Fixture::new();
    fixture.with(|live| {
        // An image from before the program leaves it to the next start.
        assert_eq!(live.reconcile_etc(), None);
        for directory in ["etc/cron.d", "usr/share/factory/etc/cron.d"] {
            fs::create_dir_all(fixture.path("box").join(directory)).unwrap();
        }
        fixture.installed("sbin/etc-reconcile", "#!/bin/sh\n");
        assert_eq!(live.reconcile_etc(), Some(Vec::new()));
        for (name, default, there) in [("motd", "new", "mine"), ("issue", "same", "same"), ("passwd", "a", "a b")] {
            fixture.installed(&format!("usr/share/factory/etc/{name}"), default);
            fixture.installed(&format!("etc/{name}"), there);
        }
        fixture.installed("usr/share/factory/etc/cron.d/removed", "job");
        for (name, there) in [("localtime", "/zone/b"), ("os-release", "/zone/a")] {
            symlink("/zone/a", fixture.path("box/usr/share/factory/etc").join(name)).unwrap();
            symlink(there, fixture.path("box/etc").join(name)).unwrap();
        }
        // Files whose defaults are gone: one is there, and one is not.
        fixture.installed("etc/gone", "kept");
        let row = |name: &str| format!("{}\t{name}\n", "0".repeat(64));
        let rows = ["cron.d/gone", "gone", "issue"].map(row).concat();
        fixture.installed("etc/.breenix-factory", &format!("BREENIX-ETC 1\ngeneration\n{rows}"));
        let own = ["cron.d/removed", "gone", "localtime", "motd"].map(str::to_owned).to_vec();
        assert_eq!(live.reconcile_etc(), Some(own));
        let trial = "[etc-reconcile] trial: /etc changes staged in /run/breenix/etc until the pair commits";
        fixture.installed("sbin/etc-reconcile", &format!("#!/bin/sh\necho '{trial}'\n"));
        assert_eq!(live.reconcile_etc(), None);

        assert_eq!(live.toolchain().unwrap(), None);
        let place = fixture.path("box").join(&TOOLCHAIN[1..]);
        fs::create_dir_all(place.join("x86_64-1-2")).unwrap();
        fs::write(place.join("CURRENT"), "x86_64-1-2\n").unwrap();
        let manifest = r#"{"files": {"lib/libc.a": {"sha256": "abc"}}}"#;
        fs::write(place.join("x86_64-1-2/MANIFEST.json"), manifest).unwrap();
        assert_eq!(live.toolchain().unwrap(), Some(("x86_64-1-2".into(), "abc".into())));
    });
}

#[test]
fn etc_is_of_a_commit_only_after_its_reconciliation_which_the_next_sync_runs() {
    let fixture = Fixture::new();
    for directory in ["etc", "usr/share/factory/etc"] {
        fs::create_dir_all(fixture.path("box").join(directory)).unwrap();
    }
    let built = fixture.path("built");
    let line = |record: &Record| {
        let own = record.outstanding.is_none().then_some(&[][..]);
        parts(Path::new("."), "new", record, own, false, "new", None)[1].clone()
    };
    fixture.with(|live| {
        let (record, _) = live.record(&image("base")).unwrap();
        let mut record = live.install(record, sync("old", "base", &[], Vec::new()), &built, BTreeMap::new()).unwrap();
        fixture.installed("sbin/etc-reconcile", "#!/bin/sh\n");
        assert_eq!(live.settle_etc(&mut record, false, Some("old")).unwrap(), Some(Vec::new()));
        assert_eq!(fixture.record()["factory"], "old");

        // The connection ends right after the programs, so this is all that the box and its record have.
        live.install(record, sync("new", "old", &[], Vec::new()), &built, BTreeMap::new()).unwrap();
        let (mut record, stopped) = live.record(&image("base")).unwrap();
        assert!(!stopped);
        assert_eq!([record.commit.as_deref(), record.factory.as_deref()], [Some("new"), Some("old")]);
        assert!(line(&record).contains("those of Breenix new are on this machine, but not in /etc"), "{}", line(&record));

        // A sync by name runs it. While it fails, it stays outstanding.
        fixture.installed("sbin/etc-reconcile", "#!/bin/sh\necho full >&2\nexit 1\n");
        record = live.install(record, sync("new", "new", &["cat"], Vec::new()), &built, BTreeMap::new()).unwrap();
        assert_eq!(live.settle_etc(&mut record, false, None).unwrap(), None);
        assert_eq!([&fixture.record()["factory"], &fixture.record()["outstanding"]], ["old", "new"]);
        fixture.installed("sbin/etc-reconcile", "#!/bin/sh\necho ran >> \"${0%/*}/../etc/runs\"\n");
        for _ in 0..2 {
            live.settle_etc(&mut record, false, None).unwrap();
        }
        assert_eq!(fs::read_to_string(fixture.path("box/etc/runs")).unwrap(), "ran\n");
        let (record, _) = live.record(&image("base")).unwrap();
        assert_eq!([record.factory.as_deref(), record.outstanding.as_deref()], [Some("new"), None]);
        assert_eq!(line(&record), "files of /etc: Breenix new");
    });
}

#[test]
fn programs_of_an_older_commit_are_named_until_a_sync_brings_them_forward() {
    let program = |breenix: Option<&str>| Program {
        wonderland: "w".into(),
        guskit: None,
        breengel: None,
        breenix: breenix.map(str::to_owned),
        version: "1".into(),
    };
    let mut record = Record {
        image: image("base"),
        commit: Some("newer".into()),
        wonderland: Some("w".into()),
        guskit: None,
        breengel: None,
        factory: None,
        outstanding: None,
        programs: BTreeMap::from([("cat".into(), program(None)), ("getconf".into(), program(Some("older")))]),
        syncs: Vec::new(),
    };
    let forward = "the next sync without names brings forward what the record lists";
    let first = "not from this box's Breenix newer or a later one: getconf from older";
    assert_eq!(older(&record, "newer", &[]).unwrap(), format!("{first}; {forward}"));
    let only = ["getconf", "/lib/libc.so", "bdm"].map(str::to_owned);
    let first = first.replace("getconf", "getconf, /lib/libc.so, bdm");
    let whole = "a sync with --commit and no names brings forward /lib/libc.so, bdm";
    assert_eq!(older(&record, "older", &only).unwrap(), format!("{first}; {forward}, and {whole}"));
    record.programs.insert("getconf".into(), program(None));
    assert_eq!(older(&record, "newer", &[]), None);
}

#[test]
fn a_cloud_machine_gets_the_defaults_of_etc_with_its_own_services() {
    let fixture = Fixture::new();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let table = "usr/share/factory/etc/breenix/services";
    let shipped = "# All.\n[sshd]\ncommand = /usr/sbin/sshd -D\n\n[bdm]\ncommand = /usr/bin/bdm\n";
    let mut wanted = Tree::from([
        fixture.built(table, shipped, "644"),
        fixture.built("usr/share/factory/etc/profile", "new", "644"),
        fixture.built("usr/share/factory/etc/passwd", "root", "644"),
    ]);
    assert_eq!(left_out(&repo, &wanted, true).unwrap(), ["/usr/share/factory/etc/passwd"]);
    cloud_services(&repo, &fixture.path("built"), &mut wanted).unwrap();
    let text = fs::read_to_string(fixture.path("built").join(table)).unwrap();
    assert!(text.contains("[sshd]\ncommand = /usr/sbin/sshd -D\n") && !text.contains("bdm"), "{text}");
    // The bytes that go out are the ones that the box is asked for.
    assert_eq!(wanted[&format!("/{table}")].node, fixture.built(table, &text, "644").1.node);
}

#[test]
fn a_sync_ends_with_the_commit_of_each_part_and_says_what_is_older() {
    let files = tempfile::tempdir().unwrap();
    let repo = files.path();
    git(repo, &["init", "-q"]).unwrap();
    let pins = "toolchain/rust-host/e6/x86_64.json";
    let old = commit(repo, &[("kernel/src/main.rs", "old"), (pins, "libc1"), ("libs/libbreenix-libc/src/lib.rs", "old")]);
    let programs = commit(repo, &[("userland/cat/src/main.rs", "new")]);
    let new = commit(repo, &[("kernel/src/main.rs", "new"), ("libs/libbreenix-libc/src/lib.rs", "new")]);
    let short = |name: &str| name[..12].to_owned();
    let mut record = Record {
        image: image("base"),
        commit: Some(new.clone()),
        wonderland: Some("w1".into()),
        guskit: Some("g1".into()),
        breengel: Some("b1".into()),
        factory: Some(new.clone()),
        outstanding: None,
        programs: BTreeMap::new(),
        syncs: Vec::new(),
    };
    let toolchain = ("x86_64-1-2".to_owned(), "libc1".to_owned());
    let own = ["hostname".to_owned(), "motd".to_owned()];
    let compiler = format!("toolchain: x86_64-1-2, from Breenix {}", short(&old));
    let lines = parts(repo, &new, &record, Some(&own), false, &old, Some(&toolchain));
    assert_eq!(lines[0], format!("programs: Breenix {}, Wonderland w1, Gus Kit g1, BreenGL b1", short(&new)));
    let stay = "but these stay as this machine has them: hostname, motd";
    assert_eq!(lines[1], format!("files of /etc: Breenix {}, {stay}", short(&new)));
    assert_eq!(lines[2], format!("kernel: Breenix {}, older than this sync's: a sync brings no kernel", short(&old)));
    assert!(lines[3].starts_with(&format!("{compiler}, older than this sync's")), "{}", lines[3]);

    // A sync of one program leaves the rest where it was.
    let program = |wonderland: &str| Program { wonderland: wonderland.into(), guskit: None, breengel: None, breenix: None, version: "1".into() };
    record.commit = Some(old.clone());
    record.factory = None;
    record.programs = BTreeMap::from([("cat".into(), program("w2")), ("ls".into(), program("w1"))]);
    let lines = parts(repo, &programs, &record, None, false, &old, Some(&toolchain));
    let older = format!("Breenix {}, older than this sync's", short(&old));
    assert_eq!(lines[0], format!("programs: {older}, Wonderland w1, Gus Kit g1, BreenGL b1; since then by name: cat"));
    assert_eq!(lines[1], format!("files of /etc: {older}"));
    assert_eq!(lines[2], format!("kernel: Breenix {}, the same as this sync's", short(&old)));
    assert_eq!(lines[3], compiler);
    // The syncs of a cloud machine left the defaults out, before they said so.
    let lines = parts(repo, &programs, &record, None, true, &old, None);
    assert_eq!([&lines[1], &lines[3]], ["files of /etc: of its image", "toolchain: none"]);
}

#[test]
fn a_whole_sync_takes_of_the_tests_only_what_a_sync_installed_and_names_the_rest() {
    let fixture = Fixture::new();
    let write = |path: &str, text: &str| {
        let path = fixture.path("box").join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    let digest = |text: &str| format!("{:x}", Sha256::digest(text));
    let (ua, ub) = ("ua:x:2001:2001::/etc/breenix/test-users/ua:/bin/bsh", "ub:x:2002:2002::/etc/breenix/test-users/ub:/bin/bsh");
    let mut ours = test_files::Ours::read(&format!(
        "file\t{0}\t/hello.txt\nfile\t{0}\t/lines.txt\nfolder\t/usr/libexec/breenix/test\nfolder\t/etc/breenix/test-ssh\n\
         account\t{ua}\naccount\t{ub}\n",
        digest("Hello")
    ))
    .unwrap();
    ours.suites = ["suite-fs", "suite-users", "suite-image"].map(str::to_owned).into();
    fixture.with(|live| {
        assert_eq!(live.tests_left(&ours).unwrap(), None);
        // The first sync installed three files, and one of them has other bytes now.
        let test = "usr/libexec/breenix/test/nested.txt";
        let first = Tree::from([
            fixture.built("sbin/suite-users", "users", "755"),
            fixture.built("sbin/suite-fs", "fs", "755"),
            fixture.built(test, "nested", "644"),
        ]);
        fs::create_dir_all(fixture.path("box/usr/libexec/breenix/test")).unwrap();
        sync_to(&fixture, live, "first", 1, &first).unwrap();
        fixture.installed("sbin/suite-fs", "changed");
        // The image put these there, and a person gave ua another key and a group.
        let own = [
            ("sbin/suite-image", "image"),
            ("sbin/suite-mine", "mine"),
            ("hello.txt", "Hello"),
            ("lines.txt", "Mine"),
            ("etc/passwd", &format!("root:x:0:0::/root:/bin/sh\n{ua}\n{}\n", ub.replace("/bin/bsh", "/bin/sh"))),
            ("etc/group", "ua:x:2001:\nug:x:2100:\nfriends:x:3000:ua\n"),
            ("etc/breenix/test-ssh/id_ed25519", "secret"),
            ("etc/breenix/test-users/ua/.ssh/authorized_keys", "ssh-ed25519 OTHER breenix-test-image\n"),
            ("root/.ssh/authorized_keys", "ssh-ed25519 OTHER breenix-test-image\n"),
        ];
        for (path, text) in own {
            write(path, text);
        }
        let wanted = Tree::from([fixture.built("usr/bin/cat", "cat", "755")]);
        let (record, _) = live.record(&image("base")).unwrap();
        let (found, left) = live.survey(&wanted, &[], &record).unwrap();
        let mut changes = select(&wanted, &found, &left, &[], &placed(&record, &found)).unwrap();
        live.keep(&mut changes).unwrap();
        let record = live.install(record, sync("second", "first", &[], changes), &fixture.path("built"), BTreeMap::new());
        assert_eq!(retired(&fixture, &record.unwrap()), ["/sbin/suite-users", &format!("/{test}")]);
        let said = live.tests_left(&ours).unwrap().unwrap();
        assert!(said.contains("sudo rm -r /hello.txt /usr/libexec/breenix/test /sbin/suite-fs /sbin/suite-image."), "{said}");
        assert!(said.contains("if nobody uses them: sudo userdel ua. "), "{said}");
        assert!(said.ends_with("/etc/breenix/test-ssh: look into them, and whether /root/.ssh/authorized_keys lists its key"), "{said}");
        for (path, text) in own {
            assert_eq!(fs::read_to_string(fixture.path("box").join(path)).unwrap(), text, "{path}");
        }
        assert_eq!(fs::read_to_string(fixture.path("box/sbin/suite-fs")).unwrap(), "changed");
        // Where each suite is ours, the short form names them.
        fs::remove_file(fixture.path("box/sbin/suite-mine")).unwrap();
        assert!(live.tests_left(&ours).unwrap().unwrap().contains(" /sbin/suite-*."));
    });
}
