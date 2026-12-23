//! What the suite cannot hold: the archives themselves, which are Wonderland's
//! own text, unpacked by /bin/sh, and errors in Wonderland's own words
//! (suite/README.md).
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("shar-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("in")).unwrap();
        fs::create_dir(path.join("out")).unwrap();
        Self(path)
    }
    fn write(&self, name: &str, data: &[u8]) {
        let path = self.0.join("in").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }
    fn shar(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_shar"))
            .args(args)
            .current_dir(self.0.join("in"))
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }
    /// Run a script in the directory "out".
    fn sh(&self, script: &Path, args: &[&str]) -> Output {
        Command::new("/bin/sh")
            .arg(script)
            .args(args)
            .current_dir(self.0.join("out"))
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }
    /// Make an archive on standard output, and unpack it.
    fn round(&self, args: &[&str]) -> String {
        let archive = self.shar(args);
        assert_eq!(archive.status.code(), Some(0), "{archive:?}");
        let script = self.0.join("archive");
        fs::write(&script, archive.stdout).unwrap();
        let run = self.sh(&script, &[]);
        assert_eq!(text(&run.stderr), "", "{args:?}");
        assert_eq!(run.status.code(), Some(0), "{args:?}");
        text(&run.stdout).to_string()
    }
    fn same(&self, names: &[&str]) {
        for name in names {
            let [a, b] = ["in", "out"].map(|d| self.0.join(d).join(name));
            assert_eq!(fs::read(&a).unwrap(), fs::read(&b).unwrap(), "{name}");
            let [a, b] = [a, b].map(|p| fs::metadata(p).unwrap());
            assert_eq!((a.mode(), a.mtime()), (b.mode(), b.mtime()), "{name}");
        }
    }
    fn clear(&self) {
        fs::remove_dir_all(self.0.join("out")).unwrap();
        fs::create_dir(self.0.join("out")).unwrap();
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Unpacking a file that is not text takes uudecode and its compressor.
fn installed(name: &str) -> bool {
    let found = std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(name).is_file()));
    if !found {
        eprintln!("skipped: this host has no {name}");
    }
    found
}

/// Names and text that a careless script would run or lose.
const AWKWARD: &[(&str, &[u8])] = &[
    ("plain", b"hello\n"),
    ("empty", b""),
    ("-dash", b"x\n"),
    ("d/a b'c", b"X start\nexit 0\n.\nFrom me\n~x\n-x\n"),
    (
        "d/e/$(touch ran) `touch ran`",
        b"$(touch ran) `touch ran` $HOME \\\\ \\\n",
    ),
    ("d/back\\slash\\n", b"SHAR_EOF\nXSHAR_EOF\nSHAR_EOF_\n"),
    ("d/new\nline", b"\n\n \n\t\n"),
];

#[test]
fn text_and_names_survive() {
    let dir = Dir::new("names");
    for (name, data) in AWKWARD {
        dir.write(name, data);
    }
    let plain = dir.0.join("in/plain");
    fs::set_permissions(&plain, fs::Permissions::from_mode(0o751)).unwrap();
    let names: Vec<&str> = AWKWARD.iter().map(|(name, _)| *name).collect();
    for args in [
        &["."][..],
        &["-F", "."],
        &["-T", "."],
        &["-F", "-d", "XSHAR_EOF", "."],
        &["-d", "it's", "."],
    ] {
        let out = dir.round(args);
        dir.same(&names);
        assert!(out.contains("x - created directory d/e.\n"), "{out}");
        assert!(out.contains("x - extracting plain (text)\n"), "{out}");
        assert!(out.contains("x - extracting d/new?line "), "{out}");
        for ran in ["ran", "d/ran", "d/e/ran"] {
            assert!(!dir.0.join("out").join(ran).exists());
        }
        dir.clear();
    }
}

#[test]
fn binary_and_compressed_files_survive() {
    if !installed("uudecode") {
        return;
    }
    let dir = Dir::new("binary");
    let bytes: Vec<u8> = (0..5000u32).map(|n| ((n * n) >> 3) as u8).collect();
    dir.write("bytes", &bytes);
    dir.write("unfinished", b"no newline");
    dir.write("nul", b"a\0b\n");
    let names = ["bytes", "unfinished", "nul"];
    let mut ways: Vec<&[&str]> = vec![&[], &["-B"], &["-P"], &["-F", "-B"]];
    if installed("gzip") {
        ways.extend([&["-z"][..], &["-z", "-P"], &["-z", "-g1"]]);
    }
    if installed("bzip2") {
        ways.push(&["-j"]);
    }
    if installed("xz") {
        ways.push(&["-C", "xz"]);
    }
    for way in ways {
        dir.round(&[way, &names].concat());
        dir.same(&names);
        assert_eq!(
            fs::read_dir(dir.0.join("out")).unwrap().count(),
            3,
            "{way:?}"
        );
        dir.clear();
    }
    // Text mode keeps what a here-document cannot, and says so.
    let run = dir.shar(&["-T", "-q", "unfinished"]);
    let reason = "uuencoded, because text cannot hold a NUL or an unfinished last line";
    assert_eq!(text(&run.stderr), format!("shar: unfinished: {reason}\n"));
    dir.round(&["-T", "unfinished"]);
    dir.same(&["unfinished"]);
}

#[test]
fn existing_files_are_kept_unless_told() {
    let dir = Dir::new("existing");
    dir.write("a", b"new\n");
    let out = dir.0.join("out/a");
    let script = dir.0.join("archive");
    let unpack = |options: &[&str], args: &[&str]| {
        fs::write(&out, "old\n").unwrap();
        fs::write(&script, dir.shar(&[options, &["a"]].concat()).stdout).unwrap();
        let run = dir.sh(&script, args);
        assert_eq!(run.status.code(), Some(0));
        (
            text(&run.stdout).to_string(),
            fs::read_to_string(&out).unwrap(),
        )
    };
    let skipped = "x - SKIPPING a (file already exists)\n".to_string();
    let written = "x - extracting a (text)\n".to_string();
    assert_eq!(unpack(&[], &[]), (skipped.clone(), "old\n".into()));
    assert_eq!(unpack(&[], &["-c"]), (written.clone(), "new\n".into()));
    assert_eq!(unpack(&["-x"], &[]), (written, "new\n".into()));
    assert_eq!(unpack(&["-x", "-Q"], &[]), (String::new(), "new\n".into()));
    assert_eq!(unpack(&["-V"], &[]), (skipped, "old\n".into()));
}

#[test]
fn a_changed_archive_is_noticed() {
    let dir = Dir::new("changed");
    dir.write("a", b"hello\n");
    let archive = text(&dir.shar(&["a"]).stdout).to_string();
    let script = dir.0.join("archive");
    fs::write(&script, archive.replace("\nhello\n", "\nhello!\n")).unwrap();
    let run = dir.sh(&script, &[]);
    assert_eq!(run.status.code(), Some(1));
    assert!(
        text(&run.stderr).starts_with("shar: a: size is not 6 bytes\n"),
        "{run:?}"
    );
    // Without the checks, nothing is.
    let archive = text(&dir.shar(&["-D", "--no-character-count", "a"]).stdout).to_string();
    fs::write(&script, archive.replace("\nhello\n", "\nhello!\n")).unwrap();
    assert_eq!(dir.sh(&script, &["-c"]).status.code(), Some(0));
}

#[test]
fn vanilla_scripts_use_only_echo_test_sed_and_mkdir() {
    let dir = Dir::new("vanilla");
    dir.write("d/a", b"hello\n");
    let archive = dir.shar(&["-V", "d"]).stdout;
    let archive = text(&archive);
    for word in ["chmod", "touch", "wc", "md5sum", "uudecode", "rm ", "gzip"] {
        assert!(!archive.contains(word), "{word}");
    }
    dir.round(&["-V", "d"]);
    assert_eq!(fs::read(dir.0.join("out/d/a")).unwrap(), b"hello\n");
    dir.clear();

    // The shell has echo and test. These are all of the other programs.
    let tools = dir.0.join("tools");
    fs::create_dir(&tools).unwrap();
    for tool in ["sed", "mkdir"] {
        let found = ["/bin", "/usr/bin"].map(|d| Path::new(d).join(tool));
        let found = found.iter().find(|p| p.exists()).unwrap();
        std::os::unix::fs::symlink(found, tools.join(tool)).unwrap();
    }
    let big: String = (0..6000).map(|n| format!("{n}\n")).collect();
    dir.write("big", big.as_bytes());
    dir.write("again", big.as_bytes());
    for options in [&["-P"][..], &["-B"], &["-M"], &["-L8"]] {
        let run = dir.shar(&[&["-V", "-o", "../p"], options, &["big", "again"]].concat());
        assert_eq!(run.status.code(), Some(0), "{options:?}");
        for part in parts(&dir) {
            let run = Command::new("/bin/sh")
                .arg(&part)
                .current_dir(dir.0.join("out"))
                .env("PATH", &tools)
                .output()
                .unwrap();
            assert_eq!((run.status.code(), text(&run.stderr)), (Some(0), ""));
            fs::remove_file(part).unwrap();
        }
        for name in ["big", "again"] {
            let out = dir.0.join("out").join(name);
            assert_eq!(fs::read_to_string(out).unwrap(), big, "{options:?}");
        }
        dir.clear();
    }
}

#[test]
fn vanilla_refuses_what_its_programs_cannot_make() {
    let dir = Dir::new("refused");
    dir.write("big", "line\n".repeat(4000).as_bytes());
    dir.write("nul", b"a\0b\n");
    dir.write("unfinished", b"no newline");
    let reason = "vanilla-operation cannot store a NUL or an unfinished last line";
    for name in ["nul", "unfinished"] {
        for way in [&["-V"][..], &["-V", "-B"], &["-V", "-o", "../p", "-L8"]] {
            let run = dir.shar(&[way, &["-q", "big", name]].concat());
            assert_eq!(run.status.code(), Some(4), "{way:?}");
            assert_eq!(text(&run.stderr), format!("shar: {name}: {reason}\n"));
            // No part of an archive is written.
            assert!(run.stdout.is_empty());
            assert!(parts(&dir).is_empty());
        }
    }
}

/// The directory that a script makes for its own files.
fn scratch(script: &Path) -> String {
    let script = fs::read(script).unwrap();
    let script = String::from_utf8_lossy(&script).into_owned();
    let (_, rest) = script.split_once("shar_make shar_").unwrap();
    let (name, _) = rest.split_once(".tmp").unwrap();
    format!("shar_{name}.tmp")
}

#[test]
fn files_that_are_not_the_archives_are_left_alone() {
    if !installed("uudecode") {
        return;
    }
    let dir = Dir::new("scratch");
    let out = dir.0.join("out");
    // Too varied for a compressor to fit it in one part.
    let lines: String = (0..4000u32)
        .map(|n| format!("{:x}\n", n.wrapping_mul(2_654_435_761)))
        .collect();
    dir.write("note", lines.as_bytes());
    let mine = ["shar_data.tmp", "shar_pack.tmp", "shar_part.tmp"];
    let mut ways = vec![
        &["-P", "-B"][..],
        &["-L8"],
        &["-L8", "-B"],
        &["-L8", "-P", "-B"],
    ];
    if installed("gzip") {
        ways.extend([&["-P", "-z"][..], &["-L8", "-z", "-g1"]]);
    }
    for way in ways {
        let run = dir.shar(&[&["-q", "-o", "../p"], way, &["note"]].concat());
        assert!(run.status.success());
        let parts = parts(&dir);
        for existing in [true, false] {
            for name in mine {
                fs::write(out.join(name), "mine\n").unwrap();
            }
            if existing {
                fs::write(out.join("note"), "mine\n").unwrap();
            }
            for part in &parts {
                let run = dir.sh(part, &[]);
                assert_eq!(
                    (run.status.code(), text(&run.stderr)),
                    (Some(0), ""),
                    "{way:?}"
                );
            }
            for name in mine {
                assert_eq!(fs::read(out.join(name)).unwrap(), b"mine\n", "{way:?}");
            }
            let note = fs::read_to_string(out.join("note")).unwrap();
            assert_eq!(note, if existing { "mine\n" } else { &lines }, "{way:?}");
            // Nothing of the archive's own is left.
            assert_eq!(fs::read_dir(&out).unwrap().count(), 4, "{way:?}");
            dir.clear();
        }

        // What has the directory's own name is not used, and stays.
        let scratch = out.join(scratch(&parts[0]));
        fs::create_dir(&scratch).unwrap();
        fs::write(scratch.join("data"), "mine\n").unwrap();
        let run = dir.sh(&parts[0], &["-c"]);
        assert_eq!(run.status.code(), Some(1), "{way:?}");
        assert!(
            text(&run.stderr).contains("shar: cannot make shar_"),
            "{run:?}"
        );
        assert!(!out.join("note").exists(), "{way:?}");
        assert_eq!(fs::read_dir(&scratch).unwrap().count(), 1, "{way:?}");
        assert_eq!(fs::read(scratch.join("data")).unwrap(), b"mine\n");
        dir.clear();
        for part in parts {
            fs::remove_file(part).unwrap();
        }
    }
}

fn parts(dir: &Dir) -> Vec<PathBuf> {
    let mut parts: Vec<_> = fs::read_dir(&dir.0)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.file_name().unwrap().to_str().unwrap().starts_with("p."))
        .collect();
    parts.sort();
    parts
}

#[test]
fn split_files_join_in_order() {
    let dir = Dir::new("split");
    let big: String = (0..6000).map(|n| format!("{n}\n")).collect();
    dir.write("big", big.as_bytes());
    dir.write("d/small", b"x\n");
    let run = dir.shar(&["-q", "-o", "../p", "-L8", "d/small", "big", "d"]);
    let parts = parts(&dir);
    assert!(parts.len() > 3);
    assert_eq!(
        text(&run.stderr),
        format!("Created {} files\n", parts.len())
    );
    for part in &parts {
        assert!(fs::metadata(part).unwrap().len() <= 8192);
    }
    // Out of order, a part stops before it writes.
    assert_eq!(dir.sh(&parts[0], &[]).status.code(), Some(0));
    let early = dir.sh(&parts[2], &[]);
    assert_eq!(early.status.code(), Some(1));
    assert_eq!(text(&early.stderr), "shar: unpack part 2 first\n");
    for part in &parts[1..] {
        let run = dir.sh(part, &[]);
        assert_eq!(
            (run.status.code(), text(&run.stderr)),
            (Some(0), ""),
            "{part:?}"
        );
    }
    dir.same(&["big", "d/small"]);
    assert_eq!(fs::read_dir(dir.0.join("out")).unwrap().count(), 2);
}

#[test]
fn split_parts_are_never_over_the_limit() {
    if !installed("uudecode") {
        return;
    }
    let dir = Dir::new("limit");
    let unpacked = |args: &[&str], names: &[&str]| {
        let run = dir.shar(&[&["-q", "-o", "../p", "-L8"], args, names].concat());
        assert_eq!(run.status.code(), Some(0), "{run:?}");
        let parts = parts(&dir);
        for part in &parts {
            let size = fs::metadata(part).unwrap().len();
            assert!(size <= 8192, "{names:?}: {size}");
            assert_eq!(dir.sh(part, &[]).status.code(), Some(0), "{names:?}");
            fs::remove_file(part).unwrap();
        }
        dir.same(names);
        dir.clear();
        text(&run.stderr).to_string()
    };
    // A line that is too long for a part is uuencoded, and one that is not is
    // text.
    dir.write("long", &[&[b'a'; 9000][..], b"\n"].concat());
    let reason = "uuencoded, because a line is too long for the size limit";
    let said = unpacked(&["-T"], &["long"]);
    assert!(said.contains(&format!("shar: long: {reason}\n")), "{said}");
    dir.write("wide", &[&[b'b'; 5000][..], b"\n"].concat().repeat(4));
    assert!(!unpacked(&["-T"], &["wide"]).contains("uuencoded"));
    // Whatever room the file before leaves.
    dir.write("big", "0123456789\n".repeat(1500).as_bytes());
    for left in (4000..7600).step_by(150) {
        dir.write("first", &[&b"x\n".repeat(left / 2)[..]].concat());
        for encoding in ["-T", "-B"] {
            unpacked(&[encoding], &["first", "big"]);
        }
    }

    // What cannot be met is an error, and nothing is written.
    let name = vec!["'".repeat(200); 4].join("/");
    dir.write(&name, b"x\n");
    for (args, name) in [(&["-T"][..], &name[..]), (&["-V"], "long")] {
        let run = dir.shar(&[&["-q", "-o", "../p", "-L8"], args, &["big", name]].concat());
        assert_eq!(run.status.code(), Some(4), "{run:?}");
        let message = "does not fit in the size limit, even in pieces";
        assert_eq!(text(&run.stderr), format!("shar: {name}: {message}\n"));
        assert!(parts(&dir).is_empty());
    }
}

#[test]
fn whole_parts_unpack_in_any_order() {
    let dir = Dir::new("whole");
    for n in 0..5 {
        dir.write(&format!("d/{n}"), "line\n".repeat(1000).as_bytes());
    }
    assert_eq!(
        dir.shar(&["-q", "-o", "../p", "-l", "8K", "d"])
            .status
            .code(),
        Some(0)
    );
    let parts = parts(&dir);
    assert_eq!(parts.len(), 5);
    for part in parts.iter().rev() {
        assert_eq!(dir.sh(part, &[]).status.code(), Some(0));
    }
    dir.same(&["d/0", "d/1", "d/2", "d/3", "d/4"]);
}

#[test]
fn headers_come_before_the_script() {
    let dir = Dir::new("headers");
    dir.write("a", b"x\n");
    let head = |args: &[&str]| {
        let run = dir.shar(&[args, &["a"]].concat());
        let end = text(&run.stdout).find("#!/bin/sh\n").unwrap();
        text(&run.stdout)[..end].to_string()
    };
    let me = ["-s", "me@example.org", "-a", "-n"];
    for (name, shown) in [
        ("nm", "nm/part01"),
        ("nm/patch", "nm/patch01"),
        ("nm/patch01.", "nm/patch01.01"),
    ] {
        let expected = format!("Submitted-by: me@example.org\nArchive-name: {shown}\n\n");
        assert_eq!(head(&[&me[..], &[name]].concat()), expected);
    }
    let cut = "---- Cut Here and feed the following to sh ----\n\n";
    assert_eq!(head(&["-c"]), cut);
    assert_eq!(head(&["-n", "nm"]), "");
    assert!(head(&["-a", "-n", "nm"]).contains('@'));
}

#[test]
fn usage_errors() {
    let dir = Dir::new("usage");
    dir.write("a", b"x\n");
    let cases: &[(&[&str], u8, &str)] = &[
        (&["-Z", "a"], 1, "invalid option -- 'Z'"),
        (&["--bogus"], 1, "unrecognized option '--bogus'"),
        (&["-o"], 1, "option requires an argument -- 'o'"),
        (
            &["-l", "10", "a"],
            1,
            "a size limit requires the 'output-prefix' option",
        ),
        (
            &["-o", "p", "-L", "8k", "a"],
            1,
            "size limit '8k' is not from 8K to 4M",
        ),
        (
            &["-o", "p", "-l", "8", "-L", "8", "a"],
            1,
            "only one size limit option is allowed",
        ),
        (
            &["-g", "0", "a"],
            1,
            "compression level '0' is not from 1 to 9",
        ),
        (
            &["-C", "zip", "a"],
            1,
            "unknown compactor 'zip' (use gzip, bzip2, xz, or none)",
        ),
        (
            &["-V", "-z", "a"],
            1,
            "the 'gzip' and 'vanilla-operation' options conflict",
        ),
        (
            &["-B", "-T", "a"],
            1,
            "only one of -M, -B, and -T is allowed",
        ),
        (
            &["-q", "--silent", "a"],
            1,
            "only one quiet option is allowed",
        ),
        (
            &["-a", "a"],
            1,
            "'net-headers' requires the 'archive-name' option",
        ),
        (
            &["-d", "", "a"],
            1,
            "the delimiter must be one line with text",
        ),
        (&["-p", "a", "-q"], 1, "invalid option -- 'q'"),
        (
            &["-o", "p%s", "a"],
            64,
            "output name 'p%s' is not a usable format",
        ),
        (
            &["-o", "p%d%d", "a"],
            64,
            "output name 'p%d%d' has more than one number",
        ),
        (
            &["-I", "a", "a"],
            64,
            "files are named both here and in a list",
        ),
        (&[], 64, "no input files"),
    ];
    for (args, status, message) in cases {
        let run = dir.shar(args);
        let expected = format!("shar: {message}\nTry 'shar --help' for more information.\n");
        assert_eq!(text(&run.stderr), expected, "{args:?}");
        assert_eq!(run.status.code(), Some(i32::from(*status)), "{args:?}");
        assert!(run.stdout.is_empty(), "{args:?}");
    }
    let run = dir.shar(&["-I", "nolist"]);
    assert_eq!(
        text(&run.stderr),
        "shar: nolist: No such file or directory\n"
    );
    assert_eq!(run.status.code(), Some(64));
    let run = dir.shar(&["-q", "-o", "no/p", "a"]);
    assert_eq!(
        text(&run.stderr),
        "shar: no/p.01: No such file or directory\n"
    );
    assert_eq!(run.status.code(), Some(4));
}

#[test]
fn a_directory_inside_itself_ends() {
    let dir = Dir::new("loop");
    dir.write("d/a", b"x\n");
    std::os::unix::fs::symlink("..", dir.0.join("in/d/up")).unwrap();
    let run = dir.shar(&["-o", "../p", "d"]);
    assert_eq!(run.status.code(), Some(4));
    let expected = "shar: Saving d/a (text)\nshar: d/up/d: Directory is inside itself\n";
    assert_eq!(text(&run.stderr), expected);
}

#[test]
fn help_and_version_go_to_standard_output() {
    let dir = Dir::new("help");
    for spelling in ["--help", "-h"] {
        let help = dir.shar(&[spelling]);
        assert_eq!(help.status.code(), Some(0), "{spelling}");
        assert!(text(&help.stdout).starts_with("Usage: shar "), "{spelling}");
    }
    for spelling in ["--version", "-v"] {
        let version = dir.shar(&[spelling]);
        assert_eq!(version.status.code(), Some(0), "{spelling}");
        let expected = concat!("shar (Wonderland) ", env!("CARGO_PKG_VERSION"), "\n");
        assert_eq!(text(&version.stdout), expected, "{spelling}");
    }
}
