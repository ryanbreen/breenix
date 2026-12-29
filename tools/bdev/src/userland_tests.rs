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
    assert_eq!(image_changes(repo, &base, &userland).unwrap(), [""; 0]);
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
    assert_eq!(image_changes(repo, &base, &kernel).unwrap(), expected);
    // A box already past the kernel change can go back to neither side of it.
    assert_eq!(image_changes(repo, &kernel, &base).unwrap(), expected);

    // The sync goes on in each case.
    assert_eq!(kernel_warning(repo, &base, &userland), None);
    let warning = kernel_warning(repo, &base, &kernel).unwrap();
    assert!(warning.contains("kernel/src/main.rs"), "{warning}");
    let unknown = kernel_warning(repo, &"0".repeat(40), &kernel).unwrap();
    assert!(unknown.starts_with("cannot compare"), "{unknown}");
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
    let missing: Vec<_> = found
        .iter()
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
    let prefix = "Breenix version 0.1.0 (kernel) (rustc nightly) #1";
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
        tool("tools/rm", "exec /bin/rm \"$@\"");
        // macOS copies a link with all that it has, but has no way to copy only a file's attributes.
        tool(
            "tools/cp",
            "case $1 in\n\
            -PT) exec /bin/cp -Pp \"$3\" \"$4\" ;;\n\
            --attributes-only) /usr/sbin/chown \"$(/usr/bin/stat -f %u:%g \"$3\")\" \"$4\"\n\
            /bin/chmod \"$(/usr/bin/stat -f %Mp%Lp \"$3\")\" \"$4\"\nexec /usr/bin/touch -r \"$3\" \"$4\" ;;\nesac\nexit 1",
        );
        // The first Breenix tar refuses this option, and a box can still have it.
        tool(
            "tools/tar",
            "case \" $* \" in *' --same-owner '*) exit 1 ;; esac\nexec /usr/bin/tar \"$@\"",
        );
        // -L, which the box's survey uses, follows symbolic links as Breenix's does.
        tool(
            "tools/stat",
            "follow=\nif [ \"$1\" = -L ]; then follow=-L; shift; fi\n\
            format=$(printf '%s' \"$2\" | sed 's/%f/%Xp/; s/%a/%Mp%Lp/; s/%y/%Fm/; s/%z/%Fc/; s/%s/%z/; s/%n/%N/')\n\
            shift 2\n\
            [ \"$1\" != - ] || shift\n\
            /usr/bin/stat $follow -f \"$format\" \"$@\" | sed 's/ 0\\([0-7]\\)/ \\1/'",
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
        version,
    };
    record.programs.insert("cat".into(), synced);
    assert_eq!(names(&record, &shared), ["init"]);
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
        version: "0.1.0".into(),
    };
    let written = libjson::to_string(&synced);
    assert_eq!(libjson::from_str::<Program>(&written).unwrap(), synced);
    record.programs.insert("guskit".into(), synced);
    assert!(!differs(&record, &new));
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
        guskit_wanted(repo, commit, asked.map(str::to_owned)).map_err(|error| error.to_string())
    };
    assert_eq!(wanted(&new, None), Ok(Some("main".into())));
    assert_eq!(wanted(&new, Some("topic")), Ok(Some("topic".into())));
    assert_eq!(wanted(&old, None), Ok(None));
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

/// The paths that the last sync retired. Each is in the sync's folder, and no longer in its place.
fn retired(fixture: &Fixture, record: &Record) -> Vec<String> {
    let sync = record.syncs.last().unwrap();
    let paths: Vec<_> = sync.retires().map(|(path, _)| path.to_owned()).collect();
    let folder = fixture.path("box").join(&sync.retired_folder()[1..]);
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
        let folder = record.syncs.last().unwrap().retired_folder();
        let folder = fixture.path("box").join(&folder[1..]);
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
fn a_last_edit_is_retired_with_its_file_and_only_what_nobody_changed_goes_later() {
    let fixture = Fixture::new();
    let tool = |name: &str| fixture.built(&format!("usr/bin/{name}"), name, "755");
    let folder = |record: &Record| {
        let folder = record.syncs.last().unwrap().retired_folder();
        fixture.path("box").join(&folder[1..])
    };
    fixture.with(|live| {
        // Each sync has one tool, and retires the one before it.
        let names = ["a", "b", "c", "d", "e", "f"];
        let mut folders = Vec::new();
        let mut time = 0;
        let mut next = |name: &str| -> Record {
            time += 1000;
            sync_to(&fixture, live, name, time, &Tree::from([tool(name)])).unwrap()
        };
        next(names[0]);
        // The edit comes after the last look at the file, and before the rename.
        let edited = fixture.path("box/usr/bin/a").display().to_string();
        fixture.once_before("usr/bin/a", &format!("printf ' edited' >> '{edited}'"));
        let mut last = None;
        for name in &names[1..] {
            let record = next(name);
            folders.push(folder(&record));
            last = Some(record);
        }
        let last = last.unwrap();
        assert!(folders[0].ends_with("19700101T000002Z-b"));
        let edited = fs::read_to_string(folders[0].join("usr/bin/a")).unwrap();
        assert_eq!(edited, "a edited");
        // Of the five, the newest three stay, and the one with the edit.
        let stay = live.prune(&last).unwrap();
        assert_eq!(stay, [last.syncs[1].retired_folder()]);
        let there: Vec<_> = folders.iter().map(|folder| folder.exists()).collect();
        assert_eq!(there, [true, false, true, true, true]);
        // A file of a person's own keeps its folder too.
        fs::write(folders[2].join("notes"), "mine").unwrap();
        let last = next("g");
        assert_eq!(live.prune(&last).unwrap().len(), 2);
        assert!(folders[2].join("usr/bin/c").exists());
        let shelter = folders[0].parent().unwrap().metadata().unwrap();
        assert_eq!(shelter.mode() & 0o777, 0o700);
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
        run(&["create", "-size", "8m", "-fs", "HFS+", "-volname", "retired", image]);
        run(&["attach", "-nobrowse", "-owners", "on", "-mountpoint", at, image]);
        fs::set_permissions(folder, fs::Permissions::from_mode(0o700)).unwrap();
        Self(folder.to_owned())
    }
}

impl Drop for Mount {
    fn drop(&mut self) {
        let _ = Command::new("/usr/bin/hdiutil").args(["detach", "-force"]).arg(&self.0).output();
    }
}

#[test]
fn a_sync_retires_to_another_file_system_and_keeps_what_changes_meanwhile() {
    let fixture = Fixture::new();
    let shelter = fixture.path("box/var/lib/breenix/retired");
    let _mount = Mount::new(&shelter, &fixture.path("retired.dmg"));
    let at = |path: &str| fixture.path("box").join(path);
    assert_ne!(shelter.metadata().unwrap().dev(), at("usr").metadata().unwrap().dev());
    let built = |path: &str, mode: &str| fixture.built(path, path, mode);
    fixture.with(|live| {
        let other = Tree::from([built("usr/bin/other", "755")]);
        let first = Tree::from([
            built("usr/bin/gone", "4711"),
            built("usr/bin/used", "755"),
            ("/usr/bin/alias".into(), link("gone")),
        ]);
        sync_to(&fixture, live, "first", 1000, &first).unwrap();
        symlink("used", at("usr/bin/mine")).unwrap();
        let was = at("usr/bin/gone").metadata().unwrap();
        let second = sync_to(&fixture, live, "second", 2000, &other).unwrap();
        // What a link leads to stays, as on one file system.
        assert_eq!(retired(&fixture, &second), ["/usr/bin/alias", "/usr/bin/gone"]);
        let folder = second.syncs.last().unwrap().retired_folder();
        let folder = at(&folder[1..]);
        let gone = folder.join("usr/bin/gone");
        assert_eq!(fs::read_to_string(&gone).unwrap(), "usr/bin/gone");
        let now = gone.metadata().unwrap();
        assert_eq!((now.mode(), now.uid(), now.gid(), now.mtime()), (was.mode(), was.uid(), was.gid(), was.mtime()));
        assert_eq!(fs::read_link(folder.join("usr/bin/alias")).unwrap(), Path::new("gone"));

        // An edit after the copy has begun, of the same length, and a new file at the name.
        let edits = [
            ("edited", "printf USR | dd of='{}' conv=notrunc 2> /dev/null"),
            ("replaced", "printf new > '{}.new'; /bin/mv '{}.new' '{}'"),
        ];
        let mut time = 3000;
        for (name, edit) in edits {
            let path = format!("usr/bin/{name}");
            let mine = Tree::from([built("usr/bin/other", "755"), built(&path, "755")]);
            sync_to(&fixture, live, "third", time, &mine).unwrap();
            let edit = edit.replace("{}", at(&path).to_str().unwrap());
            let cp = fixture.first("cp", &format!("case \" $* \" in *'/{name} '*) {edit} ;; esac"));
            let error = sync_to(&fixture, live, "fourth", time + 1000, &other).unwrap_err();
            assert!(error.to_string().contains("changed on the box during the sync"), "{error}");
            fs::write(fixture.path("tools/cp"), cp).unwrap();
            let left = fs::read_to_string(at(&path)).unwrap();
            assert_eq!(left, if name == "edited" { "USR/bin/edited" } else { "new" });
            // No copy is left either, and the next sync goes on without the file.
            let copies = Command::new("/usr/bin/find").arg(&shelter).args(["-name", name]).output();
            assert_eq!(copies.unwrap().stdout, b"");
            sync_to(&fixture, live, "fifth", time + 2000, &other).unwrap();
            assert!(at(&path).exists());
            time += 3000;
        }

        // Copies have other inodes than the record has. A folder goes all the same when its turn comes.
        for name in ["a", "b", "c"] {
            let mine = Tree::from([built("usr/bin/other", "755"), built(&format!("usr/bin/{name}"), "755")]);
            sync_to(&fixture, live, name, time, &mine).unwrap();
            time += 1000;
        }
        let last = sync_to(&fixture, live, "last", time, &other).unwrap();
        fs::write(folder.join("usr/bin/gone"), "USR/bin/gone").unwrap();
        assert_eq!(live.prune(&last).unwrap(), [second.syncs.last().unwrap().retired_folder()]);
        fs::write(folder.join("usr/bin/gone"), "usr/bin/gone").unwrap();
        fs::set_permissions(&gone, fs::Permissions::from_mode(0o4711)).unwrap();
        assert_eq!(live.prune(&last).unwrap(), Vec::<String>::new());
        assert!(!folder.exists());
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
