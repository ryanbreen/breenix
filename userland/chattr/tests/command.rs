use bu_sys::storage::{self, flag};
use std::{
    fs::File,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const USAGE: &str = "Usage: chattr [-RVf] [-v VERSION] [-p PROJECT] [+-=FLAGS]... FILE...\n";

fn chattr(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_chattr"))
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

/// A fresh directory holding `f` and `d/g`, as the suite's fixture does.
fn fixture(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("chattr-{name}-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("f"), "data\n").unwrap();
    std::fs::create_dir(dir.join("d")).unwrap();
    std::fs::write(dir.join("d/g"), "more\n").unwrap();
    dir
}

fn flags(path: &Path) -> u32 {
    storage::flags(&File::open(path).unwrap()).unwrap()
}

/// Whether the host's file system keeps the no-dump flag (d), which the
/// flag cases need; macOS and Linux's tmpfs and ext4 do.
fn keeps_no_dump(dir: &Path) -> bool {
    let probe = File::open(dir.join("f")).unwrap();
    let kept = storage::set_flags(&probe, flag::NODUMP).is_ok()
        && storage::flags(&probe).is_ok_and(|f| f & flag::NODUMP != 0);
    let _ = storage::set_flags(&probe, 0);
    if !kept {
        eprintln!("the host's file system does not keep d; skipped");
    }
    kept
}

// The usage text is this command's own, so these cases are checked here
// rather than against a reference golden.
#[test]
fn refusals_print_this_commands_usage() {
    let dir = fixture("usage");
    for (args, stderr) in [
        (&["+q", "f"][..], USAGE.to_string()),
        (&["+d"][..], USAGE.to_string()),
        (&["-p", "x", "f"][..], format!("chattr: bad project - x\n\n{USAGE}")),
    ] {
        let out = chattr(&dir, args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert_eq!(String::from_utf8_lossy(&out.stderr), stderr, "{args:?}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn modes_change_the_flags_on_the_file_and_under_r_the_child() {
    let dir = fixture("modes");
    if keeps_no_dump(&dir) {
        let (f, d, g) = (dir.join("f"), dir.join("d"), dir.join("d/g"));
        assert!(chattr(&dir, &["+d", "f"]).status.success());
        assert_ne!(flags(&f) & flag::NODUMP, 0, "+d sets d");
        assert!(chattr(&dir, &["-d", "f"]).status.success());
        assert_eq!(flags(&f) & flag::NODUMP, 0, "-d clears a set d");
        assert!(chattr(&dir, &["=d", "f"]).status.success());
        assert_ne!(flags(&f) & flag::NODUMP, 0, "=d sets d");
        assert!(chattr(&dir, &["-R", "+d", "d"]).status.success());
        assert_ne!(flags(&d) & flag::NODUMP, 0, "-R sets the directory");
        assert_ne!(flags(&g) & flag::NODUMP, 0, "-R sets the child");
        for p in [&f, &d, &g] {
            storage::set_flags(&File::open(p).unwrap(), 0).unwrap();
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

// chattr(1)'s HOSTS section: macOS and FreeBSD keep only d, i, and a, and
// refuse the other letters, removals included.
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
#[test]
fn letters_the_host_cannot_keep_are_refused_even_as_removals() {
    let dir = fixture("removal");
    for args in [&["-A", "f"][..], &["+A", "f"][..], &["=dA", "f"][..]] {
        let out = chattr(&dir, args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            "chattr: Operation not supported while setting flags on f\n",
            "{args:?}"
        );
    }
    let out = chattr(&dir, &["-f", "-A", "f"]);
    assert_eq!((out.status.code(), out.stderr.len()), (Some(1), 0));
    std::fs::remove_dir_all(&dir).unwrap();
}
