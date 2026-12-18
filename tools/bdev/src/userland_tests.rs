use super::userland::*;
use super::{git, BoxPaths};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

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
        // Breenix's bput checks stdin against the size and digest, then renames it into place.
        tool(
            "tools/bput",
            "cat > \"$1.part\"\n\
            [ \"$(wc -c < \"$1.part\" | tr -d ' ')\" = \"$2\" ]\n\
            [ \"$(shasum -a 256 < \"$1.part\" | cut -d' ' -f1)\" = \"$3\" ]\n\
            chmod \"$4\" \"$1.part\"\nmv -f \"$1.part\" \"$1\"",
        );
        tool("tools/sha256sum", "exec shasum -a 256");
        tool("tools/sync", ":");
        tool(
            "tools/stat",
            "case $2 in *%s) size=' %z' ;; *) size= ;; esac\n\
            /usr/bin/stat -f \"%Mp%Lp %u %g$size\" \"$3\" | sed 's/^0//'",
        );
        tool("ssh", &format!(
            "for request do :; done\nPATH={}:/usr/bin:/bin\nexport PATH\nrequest=${{request#\"/usr/bin/sudo '-n' \"}}\n\
             case $request in \"'/bin/bput'\"*) request=\"bput ${{request#\"'/bin/bput'\"}}\" ;; esac\n\
             exec /bin/sh -c \"$request\"",
            path("tools").display()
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
        let remote = BoxPaths {
            host: "devbox",
            source: "/unused/source",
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
    fn built(&self, path: &str, text: &str, mode: &str) -> (String, Node) {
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
        (format!("/{path}"), node)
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

    fn record(&self) -> serde_json::Value {
        let path = self.path("box/var/lib/btest/userland-sync.json");
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }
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
    fixture.installed("bin/.cat.bdev-new", "unrelated");
    symlink("../bin/cat", fixture.path("box/sbin/cat")).unwrap();
    let directory = |mode: &str| Node::Dir {
        mode: mode.into(),
        uid: fixture.uid,
        gid: fixture.gid,
    };
    Tree::from([
        // A directory's mode belongs to the box once it exists.
        ("/bin".into(), directory("700")),
        ("/usr/bu".into(), directory("755")),
        fixture.built("bin/cat", "new cat", "755"),
        fixture.built("bin/yes", "same yes", "755"),
        fixture.built("bin/ash", "new box", "755"),
        fixture.built("bin/sh", "new box", "755"),
        fixture.built("bin/tar", "moved tar", "755"),
        fixture.built("bin/[", "bracket", "755"),
        fixture.built("usr/bin/su", "su", "4755"),
        (
            "/sbin/cat".into(),
            Node::Link {
                target: "../bin/tar".into(),
            },
        ),
        (
            "/usr/bu/cat".into(),
            Node::Link {
                target: "bu".into(),
            },
        ),
    ])
}

/// What an earlier sync put on the fixture: the tar that the target commit moves.
fn tar(fixture: &Fixture) -> Tree {
    Tree::from([fixture.built("usr/bin/tar", "moved tar", "755")])
}

#[test]
fn a_sync_installs_changed_bytes_records_them_and_rolls_back() {
    let fixture = Fixture::new();
    let wanted = before(&fixture);
    let original = fixture.contents();
    // A running command keeps its inode, so the replacement must be a rename.
    let running = fs::File::open(fixture.path("box/bin/cat")).unwrap();
    fixture.with(|live| {
        let look = || live.inventory(&candidates(&wanted)).unwrap();
        let changes = select(&wanted, &look(), &[], &tar(&fixture)).unwrap();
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
        // A name this sync would stage under is someone else's file until the record is written.
        let taken = fixture
            .path("box")
            .join(&staged(&changes[0].path, 1, 0)[1..]);
        fs::write(&taken, "theirs").unwrap();
        let next = sync("next", "base", &[], changes.clone());
        live.install(record.clone(), next, &fixture.path("built"))
            .unwrap_err();
        assert_eq!(fs::read_to_string(&taken).unwrap(), "theirs");
        assert!(!live.record(&image("base")).unwrap().1);
        fs::remove_file(taken).unwrap();
        // An earlier backup that no longer holds the bytes it is named for.
        let kept = fixture.path("box/var/lib/btest/sync-prev");
        fs::create_dir_all(&kept).unwrap();
        let digest = format!("{:x}", Sha256::digest("old cat"));
        fs::write(kept.join(digest), "bad").unwrap();
        live.install(
            record,
            sync("next", "base", &[], changes),
            &fixture.path("built"),
        )
        .unwrap();
        assert_eq!(
            fixture.contents(),
            [
                "bin/.cat.bdev-new 755 unrelated",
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
        let new_cat = fixture.built("bin/cat", "new cat", "755").1;
        assert_eq!(placed.get("/bin/cat"), Some(&new_cat));
        assert_eq!(placed.get("/usr/bin/tar"), None);
        // The same commit again selects no change, and another image starts afresh.
        assert_eq!(select(&wanted, &look(), &[], &tar(&fixture)).unwrap(), []);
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
        // Applets are one file under many names again.
        let inode = |path: &str| fixture.path(path).metadata().unwrap().ino();
        assert_eq!(inode("box/bin/ash"), inode("box/bin/sh"));
        assert_eq!(fixture.record()["syncs"].as_array().unwrap().len(), 0);
    });
}

#[test]
fn one_command_can_be_synced_without_moving_the_boxs_commit() {
    let fixture = Fixture::new();
    let wanted = before(&fixture);
    fixture.with(|live| {
        let found = live.inventory(&candidates(&wanted)).unwrap();
        let changes = select(&wanted, &found, &["tar".into()], &tar(&fixture)).unwrap();
        assert_eq!(
            changes.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(),
            ["/bin/tar", "/usr/bin/tar"]
        );
        // /usr/bu is not on the box, so its cat link waits for a whole sync.
        let cat = select(&wanted, &found, &["cat".into()], &tar(&fixture)).unwrap();
        assert_eq!(
            cat.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(),
            ["/bin/cat", "/bin/tar", "/sbin/cat"]
        );
        assert!(select(&wanted, &found, &["absent".into()], &tar(&fixture)).is_err());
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
fn a_local_command_with_a_shipped_name_stays() {
    let fixture = Fixture::new();
    fixture.installed("bin/cat", "cat");
    fixture.installed("usr/bin/cat", "mine");
    let wanted = Tree::from([fixture.built("bin/cat", "cat", "755")]);
    let live = fixture.with(|live| live.inventory(&candidates(&wanted)).unwrap());
    assert_eq!(select(&wanted, &live, &[], &Tree::new()).unwrap(), []);
}

#[test]
fn a_command_that_is_a_link_brings_the_file_it_runs() {
    let fixture = Fixture::new();
    let link = |target: &str| Node::Link {
        target: target.into(),
    };
    let directory = Node::Dir {
        mode: "755".into(),
        uid: fixture.uid,
        gid: fixture.gid,
    };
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
        let changes = select(&wanted, &live, &["[".into()], &Tree::new()).unwrap();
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
        let changes = select(&wanted, &found, &[], &tar(&fixture)).unwrap();
        let (record, _) = live.record(&image("base")).unwrap();
        // /bin/sh is renamed after /bin/cat. Its failure stops the sync between the two.
        let mv = fixture.path("tools/mv");
        fs::write(
            &mv,
            "#!/bin/sh\ncase $3 in */bin/sh) exit 1 ;; esac\nexec /bin/mv \"$@\"\n",
        )
        .unwrap();
        fs::set_permissions(&mv, fs::Permissions::from_mode(0o755)).unwrap();
        live.install(
            record,
            sync("next", "base", &[], changes),
            &fixture.path("built"),
        )
        .unwrap_err();
        fs::remove_file(mv).unwrap();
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
    });
}

#[test]
fn a_failed_sync_is_told_apart_from_the_one_before_it() {
    let fixture = Fixture::new();
    fixture.installed("bin/cat", "one");
    let two = Tree::from([fixture.built("bin/cat", "two", "755")]);
    fixture.with(|live| {
        let change = |wanted: &Tree| {
            let found = live.inventory(wanted.keys()).unwrap();
            select(wanted, &found, &[], &Tree::new()).unwrap()
        };
        let base = live.record(&image("base")).unwrap().0;
        let first = sync("first", "base", &[], change(&two));
        let record = live.install(base, first, &fixture.path("built")).unwrap();
        let three = Tree::from([fixture.built("bin/cat", "three", "755")]);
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

        // Past that point, the upload of the new file fails.
        let staged = works.replacen('\n', "\ncase $1 in */bin/.bdev-*) exit 1 ;; esac\n", 1);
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
    let wanted = Tree::from([("/bin/cat".into(), file)]);
    let live = Tree::from([("/bin/cat".into(), node("755"))]);
    let error = select(&wanted, &live, &[], &Tree::new())
        .unwrap_err()
        .to_string();
    assert_eq!(error, "/bin/cat on the box has another file type");
}
