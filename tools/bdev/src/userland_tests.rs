use super::userland::*;
use super::{git, BoxPaths};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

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
        let out = root.join("out");
        CatImage {
            tree: image_tree(&root.join("disk.img"), &out, &search_path()).unwrap(),
            cat: fs::read(out.join("bin/cat")).unwrap(),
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
        live.install(record, sync, &fixture.path("built")).unwrap();
        let (record, _) = live.record(&on("kernel", "gen-a")).unwrap();
        assert_eq!((record.commit.as_str(), record.syncs.len()), ("base", 1));
        let (record, _) = live.record(&on("kernel", "gen-b")).unwrap();
        assert_eq!((record.commit.as_str(), record.syncs.len()), ("kernel", 0));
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
        let files = tempfile::tempdir().unwrap();
        let path = |name: &str| files.path().join(name);
        for directory in [
            "box/bin",
            "box/sbin",
            "box/usr/bin",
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
        tool("tools/sha256sum", "exec shasum -a 256");
        tool("tools/sync", ":");
        // Breenix's -T takes the last name as it is. macOS has only -h, which still enters
        // a directory that is not behind a link.
        for (name, flags) in [("mv", "-f"), ("ln", "-P")] {
            tool(
                &format!("tools/{name}"),
                &format!(
                    "if [ \"$1\" = {flags}T ]; then\n\
                    [ -L \"$3\" ] || [ ! -d \"$3\" ] || exit 1\n\
                    shift\nset -- {flags} -h \"$@\"\nfi\nexec /bin/{name} \"$@\""
                ),
            );
        }
        tool("tools/rm", "exec /bin/rm \"$@\"");
        // -L, which the box's survey uses, follows symbolic links as Breenix's does.
        tool(
            "tools/stat",
            "follow=\nif [ \"$1\" = -L ]; then follow=-L; shift; fi\n\
            format=$(printf '%s' \"$2\" | sed 's/%a/%Mp%Lp/; s/%s/%z/')\n\
            /usr/bin/stat $follow -f \"$format\" \"$3\" | sed 's/ 0\\([0-7]\\)/ \\1/'",
        );
        // bsync's scripts name the box's programs by absolute path. The stand-in box keeps
        // its servers under box/ and Breenix's own tools in tools/.
        tool("ssh", &format!(
            "for request do :; done\nPATH={}:/usr/bin:/bin\nexport PATH\nrequest=${{request#\"/usr/bin/sudo '-n' \"}}\n\
             case $request in\n\
             \"'/bin/bput'\"*) request=\"bput ${{request#\"'/bin/bput'\"}}\" ;;\n\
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
        for tool in ["ln", "mv", "rm"] {
            self.first(
                tool,
                &format!(
                    "case \" $* \" in *' {} '*) if mkdir '{}' 2> /dev/null; then {text}; fi ;; esac",
                    path.display(),
                    ran.display()
                ),
            );
        }
    }

    fn record(&self) -> serde_json::Value {
        let path = self.path("box/var/lib/btest/userland-sync.json");
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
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
        previous_commit: previous.into(),
        time_unix_ms: 1,
        only: only.iter().map(|name| name.to_string()).collect(),
        kept: true,
        directory_inode: String::new(),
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
fn a_sync_installs_changed_bytes_records_them_and_rolls_back() {
    let fixture = Fixture::new();
    let wanted = before(&fixture);
    let original = fixture.contents();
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
        assert!(!pending && record.commit == "base");
        // A directory that is already there is someone else's.
        let next = sync("next", "base", &[], changes.clone());
        let taken = fixture.path("box").join(&next.directory()[1..]);
        fs::create_dir(&taken).unwrap();
        fs::write(taken.join("old-0"), "theirs").unwrap();
        live.install(record.clone(), next, &fixture.path("built"))
            .unwrap_err();
        assert_eq!(fs::read_to_string(taken.join("old-0")).unwrap(), "theirs");
        assert!(!live.record(&image("base")).unwrap().1);
        fs::remove_dir_all(&taken).unwrap();
        live.install(
            record,
            sync("next", "base", &[], changes),
            &fixture.path("built"),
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

        let placed = placed(&live.record(&image("base")).unwrap().0);
        assert_eq!(placed.get("/bin/cat"), look().get("/bin/cat"));
        assert_eq!(placed.get("/usr/bin/tar"), None);
        // The same commit again selects no change, and another image starts afresh.
        assert_eq!(
            select(&wanted, &look(), &BTreeSet::new(), &[], &earlier).unwrap(),
            []
        );
        assert_eq!(live.record(&image("base")).unwrap().0.commit, "next");
        assert_eq!(live.record(&image("flashed")).unwrap().0.commit, "flashed");
        assert!(live.rollback(&image("flashed")).is_err());

        // A later edit on the box stops the rollback before it changes anything.
        fixture.installed("bin/cat", "edited");
        let edited = fixture.contents();
        let error = live.rollback(&image("base")).unwrap_err().to_string();
        assert!(
            error.ends_with("nothing was rolled back: /bin/cat"),
            "{error}"
        );
        assert_eq!(fixture.contents(), edited);
        fixture.installed("bin/cat", "new cat");

        assert_eq!(live.rollback(&image("base")).unwrap().0.commit, "base");
        assert_eq!(fixture.contents(), original);
        assert!(!taken.exists());
        assert_eq!(fixture.record()["syncs"].as_array().unwrap().len(), 0);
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
        assert_eq!(
            changes.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(),
            ["/bin/tar", "/usr/bin/tar"]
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
        let record = live
            .install(
                record,
                sync("next", "base", &["tar"], changes),
                &fixture.path("built"),
            )
            .unwrap();
        assert_eq!(record.commit, "base");
        assert_eq!(fixture.record()["commit"], "base");
        assert_eq!(fixture.record()["syncs"][0]["commit"], "next");
    });
}

#[test]
fn a_named_command_is_laid_out_as_the_image_has_it() {
    let scratch = tempfile::tempdir().unwrap();
    let at = |name: &str| scratch.path().join(name);
    fs::create_dir_all(at("programs")).unwrap();
    fs::write(at("programs/write.elf"), "write").unwrap();
    fs::write(at("programs/bracket.elf"), "bracket").unwrap();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let [root, programs, owners] =
        ["root", "programs", "owners"].map(|name| at(name).display().to_string());
    let tree = lay_out(&repo, &root, &programs, &owners).unwrap();
    let file = |text: &str, mode: &str, gid| Node::File {
        sha256: format!("{:x}", Sha256::digest(text)),
        size: text.len() as u64,
        mode: mode.into(),
        uid: 0,
        gid,
    };
    assert_eq!(tree["/usr/bin/write"].node, file("write", "2755", 5));
    let only = ["[".to_owned()];
    let changes = select(&tree, &Tree::new(), &BTreeSet::new(), &only, &Tree::new()).unwrap();
    let files: Vec<_> = changes
        .iter()
        .filter(|change| !matches!(change.new.as_ref().unwrap().node, Node::Dir { .. }))
        .map(|change| change.path.as_str())
        .collect();
    assert_eq!(files, ["/bin/[", "/usr/libexec/breenix/bracket"]);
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
        let (live, busybox) = fixture.with(|live| live.survey(&wanted, only).unwrap());
        let changes = select(&wanted, &live, &busybox, only, &Tree::new()).unwrap();
        changes.into_iter().map(|change| change.path).collect()
    };
    let shell = ["/bin/ash", "/bin/sh", "/usr/bin/psh"];
    assert_eq!(paths(&["sh".into(), "ash".into()]), shell);
    let mut gone = vec!["/bin/busybox".to_owned()];
    gone.extend(applets.iter().map(|name| format!("/{name}")));
    assert_eq!(paths(&[])[..3], shell);
    assert_eq!(paths(&[])[3..], gone);
    let original = (fixture.contents(), fixture.inode("bin/sh"));
    install_and_roll_back(&fixture, &wanted, &[], None);
    assert_eq!((fixture.contents(), fixture.inode("bin/busybox")), original);
    assert_eq!(fixture.inode(&applets[1]), original.1);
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
    assert_eq!(paths(&["sh".into()]), shell[1..]);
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
    let mut names = links.to_vec();
    names.push("usr/bin/ash");
    // The same bytes in another file are not BusyBox's file, and stay.
    fixture.installed("usr/bin/copy", "box");
    let wanted = Tree::from([
        ("/bin/ash".into(), link("../usr/bin/psh")),
        fixture.built("usr/bin/psh", "psh", "755"),
    ]);
    let original = fixture.contents();
    let identity = |path: &Path| path.metadata().map(|file| (file.dev(), file.ino())).ok();
    let busybox = identity(&fixture.path("box/bin/busybox"));
    fixture.with(|live| {
        let paths = |only: &[String]| -> Vec<String> {
            let (found, busybox) = live.survey(&wanted, only).unwrap();
            let changes = select(&wanted, &found, &busybox, only, &Tree::new()).unwrap();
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
        let (found, busybox) = live.survey(&wanted, &[]).unwrap();
        let changes = select(&wanted, &found, &busybox, &[], &Tree::new()).unwrap();
        let (record, _) = live.record(&image("base")).unwrap();
        live.install(
            record,
            sync("next", "base", &[], changes),
            &fixture.path("built"),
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
    fixture.with(|live| live.rollback(&image("base")).unwrap());
    assert_eq!(fixture.contents(), original);
    for name in names {
        assert_eq!(identity(&fixture.path("box").join(name)), busybox);
    }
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

#[test]
fn an_interrupted_sync_is_undone_by_the_same_rollback() {
    let fixture = Fixture::new();
    let wanted = before(&fixture);
    let original = fixture.contents();
    fixture.with(|live| {
        let found = live.inventory(&candidates(&wanted)).unwrap();
        let changes = select(&wanted, &found, &BTreeSet::new(), &[], &tar(&fixture)).unwrap();
        let (record, _) = live.record(&image("base")).unwrap();
        // /bin/sh is renamed after /bin/cat. Its failure stops the sync between the two.
        let mv = fixture.first("mv", "case $3 in */bin/sh) exit 1 ;; esac");
        live.install(
            record,
            sync("next", "base", &[], changes),
            &fixture.path("built"),
        )
        .unwrap_err();
        fs::write(fixture.path("tools/mv"), mv).unwrap();
        assert_eq!(
            fs::read_to_string(fixture.path("box/bin/cat")).unwrap(),
            "new cat"
        );
        assert_eq!(
            fs::read_to_string(fixture.path("box/bin/sh")).unwrap(),
            "old box"
        );

        assert!(live.record(&image("base")).unwrap().1);
        live.rollback(&image("base")).unwrap();
        assert_eq!(fixture.contents(), original);
        assert!(!live.record(&image("base")).unwrap().1);
        assert!(!fixture.path("box/var/lib/btest/userland-sync-1").exists());
    });
}

#[test]
fn a_file_created_during_the_upload_is_not_replaced() {
    let fixture = Fixture::new();
    let wanted = Tree::from([fixture.built("bin/tool", "ours", "755")]);
    let theirs = fixture.path("box/bin/tool");
    let bput = fixture.path("tools/bput");
    let works = fs::read_to_string(&bput).unwrap();
    let during = format!(
        "\ncase $1 in */new-*) echo theirs > '{}' ;; esac\n",
        theirs.display()
    );
    fs::write(&bput, works.replacen('\n', &during, 1)).unwrap();
    fixture.with(|live| {
        let found = live.inventory(wanted.keys()).unwrap();
        let changes = select(&wanted, &found, &BTreeSet::new(), &[], &Tree::new()).unwrap();
        let (record, _) = live.record(&image("base")).unwrap();
        let next = sync("next", "base", &[], changes);
        live.install(record, next, &fixture.path("built"))
            .unwrap_err();
        assert!(live.rollback(&image("base")).is_err());
    });
    assert_eq!(fs::read_to_string(theirs).unwrap(), "theirs\n");
}

#[test]
fn a_failed_sync_is_told_apart_from_the_one_before_it() {
    let fixture = Fixture::new();
    fixture.installed("bin/cat", "one");
    let two = Tree::from([fixture.built("bin/cat", "two", "755")]);
    fixture.with(|live| {
        let change = |wanted: &Tree| {
            let found = live.inventory(wanted.keys()).unwrap();
            select(wanted, &found, &BTreeSet::new(), &[], &Tree::new()).unwrap()
        };
        let base = live.record(&image("base")).unwrap().0;
        let first = sync("first", "base", &[], change(&two));
        let record = live.install(base, first, &fixture.path("built")).unwrap();
        let three = Tree::from([
            fixture.built("bin/cat", "three", "4755"),
            fixture.built("bin/su", "su", "755"),
        ]);
        let mut next = sync("next", "first", &[], change(&three));
        next.time_unix_ms = 2;

        // The upload of the pending record fails, so the box's last sync is still the first.
        let bput = fixture.path("tools/bput");
        let works = fs::read_to_string(&bput).unwrap();
        fs::write(&bput, "#!/bin/sh\nexit 1\n").unwrap();
        live.install(record.clone(), next.clone(), &fixture.path("built"))
            .unwrap_err();
        let advice = live.advice(&image("base"), &next);
        assert!(!advice.contains("--rollback"), "{advice}");

        // The next try gets past that point, and the upload of the new file fails.
        next.time_unix_ms = 3;
        let staged = works.replacen('\n', "\ncase $1 in */new-1) exit 1 ;; esac\n", 1);
        fs::write(&bput, staged).unwrap();
        live.install(record, next.clone(), &fixture.path("built"))
            .unwrap_err();
        let advice = live.advice(&image("base"), &next);
        assert!(advice.contains("--rollback"), "{advice}");
        let (record, pending) = live.record(&image("base")).unwrap();
        let shown = status(&record, pending);
        assert_eq!(shown["commit"], "first");
        assert_eq!(shown["sync"]["commit"], "first");
        assert_eq!(shown["interrupted"]["commit"], "next");

        fs::write(&bput, works).unwrap();
        live.rollback(&image("base")).unwrap();
        let (record, pending) = live.record(&image("base")).unwrap();
        let shown = status(&record, pending);
        assert_eq!(shown["commit"], "first");
        assert!(shown["interrupted"].is_null());
        // The file that did arrive had neither its recorded inode nor its full mode.
        assert!(!fixture.path("box/var/lib/btest/userland-sync-3").exists());
        let cat = fs::read_to_string(fixture.path("box/bin/cat")).unwrap();
        assert_eq!(cat, "two");
    });
}

#[test]
fn a_name_that_is_not_utf8_is_read_from_the_image() {
    let files = tempfile::tempdir().unwrap();
    let path = |name: &str| files.path().join(name);
    for directory in ["root/bin", "root/sbin", "root/usr", "out"] {
        fs::create_dir_all(path(directory)).unwrap();
    }
    fs::write(path("root/usr/child_test"), "child").unwrap();
    // As scripts/install-layout.sh does: a hard link that APFS cannot hold.
    fs::write(
        path("link"),
        b"link /usr/child_test \"/usr/child_test\xff\"\n",
    )
    .unwrap();
    let run = |program: &str, words: &[&str]| {
        let output = std::process::Command::new(program)
            .env("PATH", search_path())
            .args(words)
            .current_dir(files.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    run(
        "mke2fs",
        &["-q", "-t", "ext2", "-d", "root", "image", "1024k"],
    );
    run("debugfs", &["-w", "-f", "link", "image"]);
    let tree = image_tree(&path("image"), &path("out"), &search_path()).unwrap();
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
    assert_eq!(
        fs::read_to_string(path("out").join(&other[1..])).unwrap(),
        "child"
    );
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

/// Install `wanted` on the fixture and roll it back. `failing` is a path whose rename fails.
fn install_and_roll_back(fixture: &Fixture, wanted: &Tree, only: &[&str], failing: Option<&str>) {
    let names: Vec<_> = only.iter().map(|name| name.to_string()).collect();
    fixture.with(|live| {
        let (found, busybox) = live.survey(wanted, &names).unwrap();
        let changes = select(wanted, &found, &busybox, &names, &Tree::new()).unwrap();
        assert!(!changes.is_empty());
        let (record, _) = live.record(&image("base")).unwrap();
        let next = sync("next", "base", only, changes);
        let mv = failing
            .map(|path| fixture.first("mv", &format!("case $3 in */{path}) exit 1 ;; esac")));
        let installed = live.install(record, next, &fixture.path("built"));
        assert_eq!(installed.is_err(), failing.is_some());
        if let Some(mv) = mv {
            fs::write(fixture.path("tools/mv"), mv).unwrap();
        }
        live.rollback(&image("base")).unwrap();
    });
}

#[test]
fn a_sync_names_nothing_beside_a_live_file() {
    let fixture = Fixture::new();
    fixture.installed("bin/cat", "old");
    let wanted = Tree::from([fixture.built("bin/cat", "new", "755")]);
    let log = fixture.path("log");
    for name in ["bput", "ln", "mkdir", "mv", "rm", "rmdir"] {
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
    install_and_roll_back(&fixture, &wanted, &[], None);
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
    assert_eq!(named("", "bin"), BTreeSet::from(["/cat".to_owned()]));
    // bput writes a temporary name beside its destination, so the record waits there too.
    assert_eq!(
        named("bput", "var/lib/btest"),
        ["new-0", "record"]
            .map(|name| format!("/userland-sync-1/{name}"))
            .into()
    );
}

#[test]
fn equal_files_that_were_never_linked_stay_separate() {
    let fixture = Fixture::new();
    fixture.installed("usr/bin/alpha", "same");
    fixture.installed("usr/bin/beta", "same");
    let inodes = || ["alpha", "beta"].map(|name| fixture.inode(&format!("usr/bin/{name}")));
    let original = inodes();
    assert_ne!(original[0], original[1]);
    let wanted = Tree::from([
        fixture.built("usr/bin/alpha", "new alpha", "755"),
        fixture.built("usr/bin/beta", "new beta", "755"),
    ]);
    install_and_roll_back(&fixture, &wanted, &[], None);
    assert_eq!(inodes(), original);
}

#[test]
fn a_rollback_restores_links_to_names_the_sync_did_not_replace() {
    for (only, failing) in [(&["ash"][..], None), (&[][..], Some("bin/sh"))] {
        let fixture = Fixture::new();
        fixture.installed("bin/ash", "old box");
        fs::hard_link(fixture.path("box/bin/ash"), fixture.path("box/bin/sh")).unwrap();
        let original = fixture.inode("bin/ash");
        let wanted = Tree::from([
            fixture.built("bin/ash", "new box", "755"),
            fixture.built("bin/sh", "new box", "755"),
        ]);
        install_and_roll_back(&fixture, &wanted, only, failing);
        assert_eq!(
            ["bin/ash", "bin/sh"].map(|path| fixture.inode(path)),
            [original; 2],
            "{only:?} {failing:?}"
        );
    }
}

#[test]
fn a_link_to_a_directory_is_replaced_and_not_followed() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.path("box/local")).unwrap();
    fs::write(fixture.path("box/local/new-0"), "mine").unwrap();
    fs::write(fixture.path("box/local/old-0"), "mine").unwrap();
    symlink("../local", fixture.path("box/bin/cat")).unwrap();
    let wanted = Tree::from([fixture.built("bin/cat", "new", "755")]);
    install_and_roll_back(&fixture, &wanted, &[], None);
    for name in ["new-0", "old-0"] {
        let path = fixture.path("box/local").join(name);
        assert_eq!(fs::read_to_string(path).unwrap(), "mine");
    }
    let link = fs::read_link(fixture.path("box/bin/cat")).unwrap();
    assert_eq!(link, Path::new("../local"));
}

/// Install `text` at /bin/tool, with another owner at work just before the box touches it.
fn install_tool(fixture: &Fixture, text: &str, other: &str) -> bsync::Result<Record> {
    let wanted = Tree::from([fixture.built("bin/tool", text, "755")]);
    fixture.with(|live| {
        let found = live.inventory(wanted.keys()).unwrap();
        let changes = select(&wanted, &found, &BTreeSet::new(), &[], &Tree::new()).unwrap();
        let (record, _) = live.record(&image("base")).unwrap();
        if !other.is_empty() {
            fixture.once_before("bin/tool", other);
        }
        let next = sync("next", "base", &[], changes);
        live.install(record, next, &fixture.path("built"))
    })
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
    install_tool(&fixture, "ours", &other).unwrap_err();
    other_owners_file_is_intact(&fixture);
}

#[test]
fn a_backup_keeps_no_link_to_a_file_it_did_not_expect() {
    let (fixture, other) = other_owner();
    fixture.installed("bin/tool", "old");
    install_tool(&fixture, "ours", &other).unwrap_err();
    other_owners_file_is_intact(&fixture);
}

#[test]
fn a_rollback_never_removes_a_file_put_there_at_the_last_moment() {
    let (fixture, other) = other_owner();
    install_tool(&fixture, "ours", "").unwrap();
    fixture.once_before("bin/tool", &other);
    fixture.with(|live| live.rollback(&image("base")).unwrap_err());
    other_owners_file_is_intact(&fixture);
}

/// Put another directory, with a file in it, where the sync on the fixture made its own.
fn replace_directory(fixture: &Fixture) -> PathBuf {
    let directory = fixture.path("box/var/lib/btest/userland-sync-1");
    fs::rename(&directory, fixture.path("aside")).unwrap();
    fs::create_dir(&directory).unwrap();
    fs::write(directory.join("mine"), "mine").unwrap();
    directory.join("mine")
}

#[test]
fn a_rollback_leaves_a_directory_it_did_not_make() {
    let fixture = Fixture::new();
    install_tool(&fixture, "ours", "").unwrap();
    let mine = replace_directory(&fixture);
    // The rollback of an added file needs no backup from the directory.
    let _ = fixture.with(|live| live.rollback(&image("base")));
    assert_eq!(fs::read_to_string(mine).unwrap(), "mine");
}

#[test]
fn a_rollback_leaves_a_file_it_did_not_put_in_its_directory() {
    let fixture = Fixture::new();
    install_tool(&fixture, "ours", "").unwrap();
    let mine = fixture.path("box/var/lib/btest/userland-sync-1/mine");
    fs::write(&mine, "mine").unwrap();
    fixture.with(|live| live.rollback(&image("base")).unwrap());
    assert!(!fixture.path("box/bin/tool").exists());
    assert_eq!(fs::read_to_string(mine).unwrap(), "mine");
}

#[test]
fn an_expired_sync_takes_only_its_own_directory() {
    let fixture = Fixture::new();
    install_tool(&fixture, "ours", "").unwrap();
    let mine = replace_directory(&fixture);
    fixture.with(|live| {
        for time in 2..=5 {
            let wanted = Tree::from([fixture.built("bin/tool", &time.to_string(), "755")]);
            let found = live.inventory(wanted.keys()).unwrap();
            let changes = select(&wanted, &found, &BTreeSet::new(), &[], &Tree::new()).unwrap();
            let (record, _) = live.record(&image("base")).unwrap();
            let mut next = sync("next", "base", &[], changes);
            next.time_unix_ms = time;
            live.install(record, next, &fixture.path("built")).unwrap();
        }
    });
    let kept = [2, 3, 4, 5].map(|time| {
        let name = format!("box/var/lib/btest/userland-sync-{time}");
        fixture.path(&name).exists()
    });
    assert_eq!(kept, [false, true, true, true]);
    assert_eq!(fs::read_to_string(mine).unwrap(), "mine");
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
            live.install(record, next, &fixture.path("built")).unwrap();
        };
        install(1, &["ash"]);
        let split = inodes();
        assert_ne!(split[0], split[1]);
        install(2, &[]);
        assert_eq!(inodes()[0], inodes()[1]);
        assert_eq!(changes(&[]), []);
        live.rollback(&image("base")).unwrap();
        assert_eq!(inodes(), split);
    });
}

#[test]
fn a_sync_from_before_the_sshd_rename_uploads_through_the_server_the_box_has() {
    let fixture = Fixture::new();
    // Each server notes its name, then serves SFTP v3 as the box's server does.
    let log = fixture.path("servers");
    let server = |name: &str| {
        format!(
            "#!/bin/sh\necho {name} >> '{}'\nexec /usr/libexec/sftp-server\n",
            log.display()
        )
    };
    // A box from before the rename has bsshd and no sshd. The target commit installs sshd.
    fixture.installed("usr/sbin/bsshd", &server("bsshd"));
    let wanted = Tree::from([fixture.built("usr/sbin/sshd", &server("sshd"), "755")]);
    let checkout = fixture.path("checkout");
    fs::create_dir(&checkout).unwrap();
    git(&checkout, &["init", "-q"]).unwrap();
    let mut previous = "base".to_owned();
    for (time, text) in [(1, "first"), (2, "second")] {
        let commit = commit(&checkout, &[("toolchain/note", text)]);
        let main = ["update-ref", "refs/remotes/origin/main", "HEAD"];
        git(&checkout, &main).unwrap();
        fixture.with(|live| {
            let (record, _) = live.record(&image("base")).unwrap();
            let (found, busybox) = live.survey(&wanted, &[]).unwrap();
            let changes = select(&wanted, &found, &busybox, &[], &placed(&record)).unwrap();
            let sync = Sync {
                time_unix_ms: time,
                ..sync(&commit, &previous, &[], changes)
            };
            let built = fixture.path("built");
            send_and_install(live, &image("base"), &checkout, record, sync, &built).unwrap();
        });
        let sent = fs::read_to_string(fixture.path("box/src/toolchain/note")).unwrap();
        assert_eq!(sent, text);
        previous = commit;
    }
    // The first sync sent its source through the server the box had, before it
    // installed sshd. The next sync sent its source through sshd.
    assert_eq!(fs::read_to_string(log).unwrap(), "bsshd\nsshd\n");
}
