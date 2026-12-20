//! Effects on files that a suite case cannot set up or record.
use std::{
    fs,
    io::Write,
    os::unix::fs::{symlink, FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("lzop-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn write(&self, name: &str, data: &[u8], mode: u32) {
        fs::write(self.path(name), data).unwrap();
        fs::set_permissions(self.path(name), fs::Permissions::from_mode(mode)).unwrap();
    }

    fn lzop(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_lzop"))
            .args(args)
            .current_dir(&self.0)
            .env_remove("LZOP")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    #[track_caller]
    fn good(&self, args: &[&str]) {
        let out = self.lzop(args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && err.is_empty(), "{args:?}: {err}");
    }

    fn names(&self) -> Vec<String> {
        let entries = fs::read_dir(&self.0).unwrap();
        let mut names: Vec<_> = entries
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Text that shrinks, over more than one block.
fn text() -> Vec<u8> {
    (0..60_000)
        .flat_map(|n| format!("{n}\n").into_bytes())
        .collect()
}

#[test]
fn set_id_bits_are_not_restored() {
    let dir = Dir::new("set-id");
    dir.write("f", b"data\n", 0o6751);
    dir.good(&["f"]);
    let mode = |name| fs::metadata(dir.path(name)).unwrap().mode() & 0o7777;
    assert_eq!(mode("f.lzo"), 0o751);
    // The header still holds them.
    dir.good(&["-df", "f.lzo"]);
    assert_eq!(mode("f"), 0o751);
}

#[test]
fn devices_take_output_in_place() {
    let dir = Dir::new("device");
    dir.write("f", &text(), 0o644);
    let refused = dir.lzop(&["-o", "/dev/null", "f"]);
    assert_eq!(refused.status.code(), Some(1));
    dir.good(&["-f", "-o", "/dev/null", "f"]);
    let null = fs::metadata("/dev/null").unwrap();
    assert!(null.file_type().is_char_device());
    symlink("/dev/null", dir.path("link")).unwrap();
    dir.good(&["-f", "-o", "link", "f"]);
    let link = fs::symlink_metadata(dir.path("link")).unwrap();
    assert!(link.is_symlink());
    assert_eq!(dir.names(), ["f", "link"]);
}

#[test]
fn links_are_followed_for_input_and_replaced_for_output() {
    let dir = Dir::new("links");
    dir.write("target", b"target\n", 0o600);
    dir.write("other", b"other\n", 0o644);
    symlink("target", dir.path("in")).unwrap();
    symlink("other", dir.path("out")).unwrap();
    dir.good(&["-o", "in.lzo", "in"]);
    let refused = dir.lzop(&["-d", "-o", "out", "in.lzo"]);
    assert_eq!(refused.status.code(), Some(1));
    dir.good(&["-df", "-o", "out", "in.lzo"]);
    let out = fs::symlink_metadata(dir.path("out")).unwrap();
    assert!(out.is_file());
    assert_eq!(fs::read(dir.path("out")).unwrap(), b"target\n");
    assert_eq!(fs::read(dir.path("other")).unwrap(), b"other\n");
}

#[test]
fn shared_output_keeps_inputs_until_it_is_complete() {
    let dir = Dir::new("shared");
    dir.write("a", b"first\n", 0o644);
    dir.write("b", b"second\n", 0o644);
    dir.good(&["a", "b"]);
    let packed = fs::read(dir.path("b.lzo")).unwrap();
    dir.write("cut.lzo", &packed[..packed.len() - 4], 0o644);
    dir.write("out", b"old\n", 0o644);
    // The second input fails, so neither the old output nor an input goes away.
    let failed = dir.lzop(&["-dfU", "-o", "out", "a.lzo", "cut.lzo"]);
    assert_eq!(failed.status.code(), Some(1));
    assert_eq!(fs::read(dir.path("out")).unwrap(), b"old\n");
    assert_eq!(dir.names(), ["a", "a.lzo", "b", "b.lzo", "cut.lzo", "out"]);
    dir.good(&["-dfU", "-o", "out", "a.lzo", "b.lzo"]);
    assert_eq!(fs::read(dir.path("out")).unwrap(), b"first\nsecond\n");
    assert_eq!(dir.names(), ["a", "b", "cut.lzo", "out"]);
}

#[test]
fn listing_and_testing_win_over_restoring() {
    let dir = Dir::new("modes");
    dir.write("f", b"data\n", 0o644);
    dir.good(&["f"]);
    dir.write("f", b"sentinel", 0o644);
    let run = |options: &str| {
        let out = dir.lzop(&[options, "f.lzo"]);
        assert!(out.status.success(), "{options}");
        assert_eq!(fs::read(dir.path("f")).unwrap(), b"sentinel", "{options}");
        assert_eq!(dir.names(), ["f", "f.lzo"], "{options}");
        (!out.stdout.is_empty(), !out.stderr.is_empty())
    };
    for test in ["-tdfU", "-dtfU", "-txfU", "-xtfU"] {
        assert_eq!(run(test), (false, true), "{test}");
    }
    for list in ["-ldfU", "-dlfU", "-lxfU", "-ltfU", "-tlfU"] {
        assert_eq!(run(list), (true, false), "{list}");
    }
}

#[test]
fn a_test_checks_sums_even_without_checksums() {
    let dir = Dir::new("test-sums");
    dir.write("f", b"abc", 0o644);
    dir.good(&["f"]);
    let mut bad = fs::read(dir.path("f.lzo")).unwrap();
    let last = bad.len() - 5;
    bad[last] = b'b';
    dir.write("f.lzo", &bad, 0o644);
    for args in [["-tF", "f.lzo"], ["-Ft", "f.lzo"]] {
        let out = dir.lzop(&args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(err.contains("Checksum error"), "{args:?}: {err}");
    }
    // Restoring still takes -F at its word.
    assert_eq!(dir.lzop(&["-dcF", "f.lzo"]).stdout, b"abb");
}

#[test]
fn a_name_that_is_only_a_suffix_is_compressed() {
    let dir = Dir::new("only-suffix");
    for name in [".lzo", ".LZOP", ".tzo"] {
        dir.write(name, b"a", 0o644);
        dir.good(&["-k", name]);
        assert!(dir.path(&format!("{name}.lzo")).exists());
    }
    // The reference looks at the operand, so a directory counts as a stem.
    fs::create_dir(dir.path("d")).unwrap();
    dir.write("d/.lzo", b"a", 0o644);
    assert_eq!(dir.lzop(&["-k", "d/.lzo"]).status.code(), Some(2));
}

#[test]
fn a_bad_input_keeps_the_shared_output_and_every_input() {
    let dir = Dir::new("shared-bad");
    dir.write("good", b"good\n", 0o644);
    dir.good(&["good"]);
    dir.write("bad.lzo", b"invalid", 0o644);
    dir.write("out", b"original", 0o644);
    fs::create_dir(dir.path("d1")).unwrap();
    fs::create_dir(dir.path("d2")).unwrap();
    let names = dir.names();
    // The inputs that fail do so before their first block.
    for (args, status) in [
        (&["-df", "-o", "out", "bad.lzo"][..], 1),
        (&["-dfU", "-o", "out", "good.lzo", "bad.lzo"], 1),
        (&["-dfU", "-o", "out", "good.lzo", "missing"], 1),
        (&["-f", "-o", "out", "d1", "d2"], 2),
    ] {
        assert_eq!(dir.lzop(args).status.code(), Some(status), "{args:?}");
        assert_eq!(fs::read(dir.path("out")).unwrap(), b"original", "{args:?}");
        assert_eq!(dir.names(), names, "{args:?}");
    }
}

#[test]
fn members_replace_nothing_until_the_whole_input_passes() {
    let dir = Dir::new("members");
    dir.write("one", b"first\n", 0o644);
    dir.write("two", b"second\n", 0o644);
    dir.good(&["-o", "both.lzo", "one", "two"]);
    let whole = fs::read(dir.path("both.lzo")).unwrap();
    dir.write("cut.lzo", &whole[..whole.len() - 1], 0o644);
    dir.write("one", b"saved\n", 0o644);
    fs::remove_file(dir.path("two")).unwrap();
    let failed = dir.lzop(&["-dfNU", "cut.lzo"]);
    assert_eq!(failed.status.code(), Some(1));
    assert_eq!(fs::read(dir.path("one")).unwrap(), b"saved\n");
    assert_eq!(dir.names(), ["both.lzo", "cut.lzo", "one"]);
    dir.good(&["-dfNU", "both.lzo"]);
    assert_eq!(fs::read(dir.path("one")).unwrap(), b"first\n");
    assert_eq!(fs::read(dir.path("two")).unwrap(), b"second\n");
    assert_eq!(dir.names(), ["cut.lzo", "one", "two"]);
}

#[test]
fn stored_paths_do_not_go_through_links() {
    let dir = Dir::new("stored-links");
    for name in ["sub", "sub/deep", "in", "outside", "outside/deep"] {
        fs::create_dir(dir.path(name)).unwrap();
    }
    dir.write("sub/deep/data", b"payload\n", 0o644);
    dir.good(&["-P", "-o", "in/a.lzo", "sub/deep/data"]);
    let outside = dir.path("outside/deep/data");
    symlink("../outside", dir.path("in/sub")).unwrap();
    for args in [&["-dP", "in/a.lzo"][..], &["-dfP", "in/a.lzo"]] {
        assert_eq!(dir.lzop(args).status.code(), Some(1), "{args:?}");
        assert!(!outside.exists(), "{args:?}");
        assert_eq!(fs::read_dir(dir.path("outside/deep")).unwrap().count(), 0);
    }
    // Missing directories are made, and a link as the last part is replaced.
    fs::remove_file(dir.path("in/sub")).unwrap();
    dir.good(&["-dP", "in/a.lzo"]);
    let restored = dir.path("in/sub/deep/data");
    assert_eq!(fs::read(&restored).unwrap(), b"payload\n");
    fs::remove_file(&restored).unwrap();
    symlink("/dev/null", &restored).unwrap();
    dir.good(&["-dfP", "in/a.lzo"]);
    assert!(fs::symlink_metadata(&restored).unwrap().is_file());
}

#[test]
fn names_cannot_leave_the_directory() {
    let dir = Dir::new("names");
    dir.write("name", b"data\n", 0o644);
    dir.good(&["name"]);
    let good = fs::read(dir.path("name.lzo")).unwrap();
    fs::create_dir(dir.path("in")).unwrap();
    // A name of the same length, with a new header sum.
    let mut bad = good;
    bad[34..38].copy_from_slice(b"../x");
    let sum = adler32(&bad[9..38]);
    bad[38..42].copy_from_slice(&sum.to_be_bytes());
    dir.write("in/a.lzo", &bad, 0o644);
    dir.good(&["-dP", "in/a.lzo"]);
    assert_eq!(dir.names(), ["in", "name", "name.lzo"]);
    assert_eq!(fs::read(dir.path("in/a")).unwrap(), b"data\n");
}

fn adler32(bytes: &[u8]) -> u32 {
    let (mut a, mut b) = (1_u32, 0_u32);
    for &byte in bytes {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    b << 16 | a
}

#[test]
fn blocks_go_through_a_pipe_at_every_level() {
    let plain = text();
    for level in ["-1", "-5", "-9"] {
        let packed = pipe(&[level], &plain);
        assert!(packed.len() < plain.len());
        assert!(pipe(&["-d"], &packed) == plain);
    }
}

fn pipe(args: &[&str], input: &[u8]) -> Vec<u8> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_lzop"))
        .args(args)
        .current_dir(Path::new("/"))
        .env_remove("LZOP")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    std::thread::scope(|scope| {
        scope.spawn(move || stdin.write_all(input).unwrap());
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        out.stdout
    })
}
