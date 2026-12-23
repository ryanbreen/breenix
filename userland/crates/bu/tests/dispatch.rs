use std::ffi::OsStr;
use std::os::unix::process::ExitStatusExt;
use std::os::unix::{ffi::OsStrExt, process::CommandExt};
use std::process::{Command, Output};
use std::{fs, io};

fn bu() -> Command {
    Command::new(env!("CARGO_BIN_EXE_bu"))
}

#[test]
fn basename_selects_command_and_preserves_status() {
    let out = bu()
        .arg0("/bin/grep")
        .arg("needle")
        .arg("/dev/null")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stderr.is_empty());
}

#[test]
fn subcommand_becomes_argv_zero_and_keeps_bytes() {
    let out = bu()
        .args(["awk", "BEGIN { print ARGV[0], ARGV[1] }"])
        .arg(OsStr::from_bytes(b"x\xff"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, b"awk x\xff\n");
    assert!(out.stderr.is_empty());
}

/// login(1) starts a shell under its name after a dash, and psh is sh and ash too.
#[test]
fn shell_names_start_psh() {
    for name in ["psh", "-psh", "sh", "-sh", "ash", "/bin/sh"] {
        let out = bu()
            .arg0(name)
            .args(["-c", "echo \"$0\""])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{name}: {out:?}");
        assert_eq!(out.stdout, format!("{name}\n").as_bytes(), "{name}");
    }
    // The same names work as the first operand, and $0 is still the name given.
    for name in ["psh", "sh", "ash"] {
        let out = bu().args([name, "-c", "echo \"$0\""]).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "bu {name}: {out:?}");
        assert_eq!(out.stdout, format!("{name}\n").as_bytes(), "bu {name}");
    }
    let out = bu().arg0("-nologin").output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    // The dash stands for a login shell only in the invoked name.
    let out = bu().arg("-true").output().unwrap();
    assert_eq!(out.status.code(), Some(127), "{out:?}");
}

#[test]
fn version_option_names_bu_itself() {
    let out = bu().arg("--version").output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let want = concat!("bu (Wonderland) ", env!("CARGO_PKG_VERSION"), "\n");
    assert_eq!(out.stdout, want.as_bytes());
    assert!(out.stderr.is_empty());
}

#[test]
fn unknown_name_is_reported_verbatim() {
    let out = bu().arg(OsStr::from_bytes(b"bad\xff")).output().unwrap();
    assert_eq!(out.status.code(), Some(127));
    assert_eq!(out.stderr, b"bu: unknown command: bad\xff\n");
    assert!(out.stdout.is_empty());
}

#[test]
fn installed_names_match_list_and_preserve_existing_files() {
    let list = bu().arg("--list").output().unwrap();
    assert!(list.status.success());
    let names = std::str::from_utf8(&list.stdout)
        .unwrap()
        .lines()
        .collect::<Vec<_>>();
    let commands = include_str!("../../../core.tsv")
        .lines()
        .filter(|s| !s.starts_with('#') && !s.contains('/'))
        .collect::<Vec<_>>();
    for command in &commands {
        assert!(names.contains(command), "missing {command}");
    }
    #[cfg(not(target_os = "breenix"))]
    {
        // The portable mirror ships core.tsv without the guest layout. The
        // layout links each fsck-TYPE and mkfs-TYPE under both spellings.
        // setarch(8) also answers to the names of the personas it sets.
        let mut expected = ["[", "c++filt", "mklost+found"]
            .into_iter()
            .chain(["linux32", "linux64", "uname26", "i386", "x86_64"])
            .map(str::to_owned)
            .collect::<Vec<_>>();
        for command in commands {
            expected.push(command.to_owned());
            if command.starts_with("fsck-") || command.starts_with("mkfs-") {
                expected.push(command.replacen('-', ".", 1));
            }
        }
        expected.sort_unstable();
        assert_eq!(names, expected);
    }
    for mode in ["--symlink", "--hardlink"] {
        let dir = std::env::temp_dir().join(format!("bu-{}-{mode}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        // A hard link needs the executable on the same filesystem.
        let exe = dir.join("bin/bu");
        fs::create_dir(dir.join("bin")).unwrap();
        fs::copy(env!("CARGO_BIN_EXE_bu"), dir.join("bin/real")).unwrap();
        std::os::unix::fs::symlink("real", &exe).unwrap();
        let install = || {
            Command::new(&exe)
                .arg("--install")
                .arg(&dir)
                .arg(mode)
                .output()
                .unwrap()
        };
        let result = install();
        assert!(result.status.success(), "{result:?}");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), names.len() + 1);
        for name in &names {
            let path = dir.join(name);
            assert!(path.is_file());
            assert_eq!(path.is_symlink(), mode == "--symlink");
        }
        assert!(Command::new(dir.join("["))
            .args(["x", "]"])
            .status()
            .unwrap()
            .success());
        assert_eq!(
            Command::new(dir.join("false")).status().unwrap().code(),
            Some(1)
        );
        let first = dir.join(names[0]);
        fs::remove_file(&first).unwrap();
        fs::write(&first, b"keep").unwrap();
        assert!(!install().status.success());
        assert_eq!(fs::read(&first).unwrap(), b"keep");
        fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn install_through_relative_symlink_to_sibling_directory() {
    use std::os::unix::fs::{symlink, MetadataExt};

    let root = std::env::temp_dir().join(format!("bu-relative-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("bin")).unwrap();
    fs::create_dir(root.join("lib")).unwrap();
    let real = root.join("lib/bu");
    fs::copy(env!("CARGO_BIN_EXE_bu"), &real).unwrap();
    symlink("../lib/bu", root.join("bin/bu")).unwrap();
    for mode in ["--hardlink", "--symlink"] {
        let dir = root.join(mode);
        let install = Command::new(root.join("bin/bu"))
            .arg("--install")
            .arg(&dir)
            .arg(mode)
            .output()
            .unwrap();
        assert!(install.status.success(), "{install:?}");
        let clear = dir.join("clear");
        assert_eq!(clear.is_symlink(), mode == "--symlink");
        assert_eq!(
            clear.metadata().unwrap().ino(),
            real.metadata().unwrap().ino()
        );
        let out = Command::new(clear).arg("-x").output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(out.stdout, b"\x1b[H\x1b[2J");
    }
    fs::remove_dir_all(root).unwrap();
}

fn closed_pipe(name: &str, option: &str, ignored: bool) -> Output {
    let (reader, writer) = io::pipe().unwrap();
    drop(reader);
    let mut cmd = bu();
    if ignored {
        // The Rust test process ignores SIGPIPE. Command normally resets it.
        bu_sys::preserve_sigpipe(&mut cmd);
    }
    cmd.arg0(name).arg(option).stdout(writer).output().unwrap()
}

#[test]
fn standalone_pipe_dispositions() {
    let pipe = Some(bu_sys::signal::SIGPIPE);
    assert_eq!(closed_pipe("yes", "x", true).status.signal(), pipe);
    assert_eq!(closed_pipe("nice", "--help", false).status.signal(), pipe);
    assert_eq!(closed_pipe("nice", "--help", true).status.code(), Some(1));
    assert_eq!(
        closed_pipe("strings", "--help", false).status.code(),
        Some(1)
    );
}

#[test]
fn archive_information_write_errors() {
    for (name, option) in [
        ("cpio", "--help"),
        ("cpio", "--version"),
        ("tar", "--show-defaults"),
    ] {
        let out = closed_pipe(name, option, false);
        assert_eq!(out.status.code(), Some(1), "{name} {option}: {out:?}");
        assert!(out
            .stderr
            .starts_with(format!("{name}: write error: ").as_bytes()));
    }
}

#[test]
fn closed_output_statuses() {
    let mut codes = Vec::new();
    for name in ["vi", "view"] {
        let (reader, writer) = io::pipe().unwrap();
        drop(reader);
        let out = bu().args([name, "a", "b"]).stdout(writer).output().unwrap();
        codes.push((name, out.status.code()));
    }
    for args in [
        &["kill"][..],
        &["cpio", "-o"],
        &["xargs", "--show-limits", "-r"],
        &["tar", "tf", "/dev/null"],
        &["reset"],
    ] {
        let (reader, writer) = io::pipe().unwrap();
        drop(reader);
        let mut cmd = bu();
        // Detach reset from any controlling terminal.
        bu_sys::launch::new_session(&mut cmd, false);
        let out = cmd.args(args).stderr(writer).output().unwrap();
        codes.push((args[0], out.status.code()));
    }
    assert_eq!(
        codes,
        [
            ("vi", Some(1)),
            ("view", Some(1)),
            ("kill", Some(1)),
            ("cpio", Some(0)),
            ("xargs", Some(0)),
            ("tar", Some(2)),
            ("reset", Some(1)),
        ]
    );
}

#[cfg(any(target_os = "linux", target_os = "breenix"))]
#[test]
fn nested_flock_keeps_its_name() {
    for mode in ["--symlink", "--hardlink"] {
        let dir = std::env::temp_dir().join(format!("nested-{}-{mode}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let exe = dir.join("bu");
        fs::copy(env!("CARGO_BIN_EXE_bu"), &exe).unwrap();
        assert!(Command::new(exe)
            .arg("--install")
            .arg(&dir)
            .arg(mode)
            .status()
            .unwrap()
            .success());
        let out = Command::new(dir.join("flock"))
            .current_dir(&dir)
            .args([
                "-x",
                "lock",
                "/proc/self/exe",
                "-n",
                "-E",
                "42",
                "lock",
                "true",
            ])
            .output()
            .unwrap();
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(out.status.code(), Some(42), "{mode}: {out:?}");
        assert!(out.stderr.is_empty());
    }
}
