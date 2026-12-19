//! btest probes. All paths are relative to the fresh case directory.
#![forbid(unsafe_code)]
use bu_copy::{Backup, Engine, Follow, Options, Outcome, Overwrite, Preserve, Sparse};
use std::{
    env,
    ffi::OsStr,
    fs, io,
    os::unix::ffi::OsStrExt,
    os::unix::fs::{symlink, MetadataExt, PermissionsExt},
    path::Path,
};

fn copy(opts: Options, from: &str, to: &str) -> io::Result<Outcome> {
    Engine::new(opts).run(Path::new(from), Path::new(to), |_| {
        panic!("unexpected prompt")
    })
}

fn archive() -> io::Result<()> {
    fs::create_dir("tree")?;
    fs::write("tree/a", "payload")?;
    fs::hard_link("tree/a", "tree/b")?;
    fs::set_permissions("tree/a", fs::Permissions::from_mode(0o641))?;
    bu_sys::set_file_times(
        Path::new("tree/a"),
        (1700000000, 123456789),
        (1700000001, 987654321),
        false,
    )?;
    let opts = Options {
        preserve: Preserve::ALL,
        ..Options::recursive()
    };
    copy(opts, "tree", "out")?;
    for name in ["", "/a", "/b"] {
        let a = fs::metadata(format!("tree{name}"))?;
        let b = fs::metadata(format!("out{name}"))?;
        assert_ne!(a.ino(), b.ino());
        assert_eq!(
            (a.uid(), a.gid(), a.mode(), a.mtime(), a.mtime_nsec()),
            (b.uid(), b.gid(), b.mode(), b.mtime(), b.mtime_nsec())
        );
    }
    let a = fs::metadata("out/a")?;
    assert_eq!((a.atime_nsec(), a.mtime_nsec()), (123456789, 987654321));
    assert_eq!(a.ino(), fs::metadata("out/b")?.ino());
    assert_eq!(fs::read("out/b")?, b"payload");
    Ok(())
}

fn follow() -> io::Result<()> {
    fs::create_dir("tree")?;
    fs::write("tree/file", "bytes")?;
    symlink("file", "tree/link")?;
    symlink("tree", "root")?;
    copy(Options::recursive(), "root", "p")?;
    assert_eq!(fs::read_link("p")?, Path::new("tree"));
    for (follow, out) in [(Follow::Arguments, "h"), (Follow::Logical, "l")] {
        copy(
            Options {
                follow,
                ..Options::recursive()
            },
            "root",
            out,
        )?;
        assert!(!Path::new(out).is_symlink());
        assert_eq!(
            Path::new(out).join("link").is_symlink(),
            follow == Follow::Arguments
        );
    }
    copy(Options::install(), "tree/link", "installed")?;
    assert_eq!(fs::metadata("installed")?.mode() & 0o7777, 0o755);
    assert!(!Path::new("installed").is_symlink());
    assert!(copy(Options::recursive(), "tree", "root/nested").is_err());
    assert!(!Path::new("tree/nested").exists());
    Ok(())
}

fn sparse() -> io::Result<()> {
    let mut data = vec![0; 131073];
    data[4096] = 1;
    fs::write("in", &data)?;
    for (sparse, from, to) in [
        (Sparse::Always, "in", "holes"),
        (Sparse::Auto, "holes", "auto"),
        (Sparse::Never, "holes", "dense"),
    ] {
        copy(
            Options {
                sparse,
                ..Options::default()
            },
            from,
            to,
        )?;
        assert_eq!(fs::read(to)?, data);
    }
    let blocks = |p: &str| fs::metadata(p).unwrap().blocks();
    assert!(blocks("holes") < blocks("dense"));
    assert_eq!(blocks("auto"), blocks("holes"));
    Ok(())
}

fn moving(fail: bool) -> io::Result<()> {
    fs::create_dir("src")?;
    fs::write("src/a", "data")?;
    symlink("missing", "src/link")?;
    let mut engine = Engine::new(Options::moving());
    if fail {
        fs::create_dir("src/b")?;
        fs::write("src/b/file", "payload")?;
        fs::set_permissions("src/b", fs::Permissions::from_mode(0o555))?;
        fs::create_dir("src/z")?;
        fs::set_permissions("src/z", fs::Permissions::from_mode(0o000))?;
        let result = engine.cross_device(Path::new("src"), Path::new("dst"), |_| unreachable!());
        fs::set_permissions("src/b", fs::Permissions::from_mode(0o755))?;
        fs::set_permissions("src/z", fs::Permissions::from_mode(0o700))?;
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read("src/a")?, b"data");
        assert_eq!(fs::read_dir(".")?.count(), 1);
    } else {
        fs::hard_link("src/a", "other")?;
        engine.cross_device(Path::new("src"), Path::new("dst"), |_| unreachable!())?;
        assert!(!Path::new("src").exists());
        assert_eq!(fs::read("dst/a")?, b"data");
        assert_eq!(fs::read_link("dst/link")?, Path::new("missing"));
        let ino = fs::metadata("dst/a")?.ino();
        engine.cross_device(Path::new("other"), Path::new("second"), |_| unreachable!())?;
        assert_eq!(fs::metadata("second")?.ino(), ino);
        copy(Options::moving(), "dst/a", "renamed")?;
        assert_eq!(fs::metadata("renamed")?.ino(), ino);
    }
    Ok(())
}

fn numbered_links() -> io::Result<()> {
    fs::create_dir("dir")?;
    fs::write("a", "one")?;
    fs::hard_link("a", "b")?;
    let mut engine = Engine::new(Options {
        backup: Backup::Numbered,
        ..Options::moving()
    });
    for src in ["a", "b"] {
        engine.cross_device(Path::new(src), Path::new("dir/x"), |_| unreachable!())?;
        assert!(!Path::new(src).try_exists()?);
    }
    assert_eq!(fs::read_dir("dir")?.count(), 2);
    assert_eq!(fs::read("dir/x")?, b"one");
    assert_eq!(
        fs::metadata("dir/x")?.ino(),
        fs::metadata("dir/x.~1~")?.ino()
    );
    Ok(())
}

fn aliases() -> io::Result<()> {
    let mut engine = Engine::new(Options::default());
    for name in ["a", "b"] {
        engine.run(
            &Path::new("s").join(name),
            &Path::new("dir").join(name),
            |_| unreachable!(),
        )?;
    }
    assert_eq!(fs::read("dir/t")?, b"B");
    assert!(Path::new("dir/a").is_symlink() && Path::new("dir/b").is_symlink());
    Ok(())
}

fn overlay() -> io::Result<()> {
    let mut engine = Engine::new(Options {
        preserve: Preserve::ALL,
        ..Options::recursive()
    });
    for src in ["base/etc", "site/etc"] {
        engine.run(Path::new(src), Path::new("dir/etc"), |_| unreachable!())?;
    }
    assert_eq!(fs::read("dir/etc/conf")?, b"custom");
    Ok(())
}

fn repeat_numbered() -> io::Result<()> {
    let mut engine = Engine::new(Options {
        backup: Backup::Numbered,
        ..Options::moving()
    });
    for src in ["d1/x", "d2/x"] {
        engine.run(Path::new(src), Path::new("dir/x"), |_| unreachable!())?;
        assert!(!Path::new(src).try_exists()?);
    }
    assert_eq!(fs::read("dir/x")?, b"two");
    assert_eq!(fs::read("dir/x.~1~")?, b"one");
    Ok(())
}

fn repeated(links: bool) -> io::Result<()> {
    let moving = links || env::var_os("BU_COPY_MOVE").is_some();
    if links {
        for dir in ["d1", "d2", "dir"] {
            fs::create_dir(dir)?;
        }
        fs::write("d1/x", "one")?;
        fs::hard_link("d1/x", "d2/x")?;
    }
    let mut engine = Engine::new(if moving {
        Options::moving()
    } else {
        Options::default()
    });
    let dst = Path::new("dir/x");
    let mut run = |src: &str| {
        if links {
            engine.cross_device(Path::new(src), dst, |_| unreachable!())
        } else {
            engine.run(Path::new(src), dst, |_| unreachable!())
        }
    };
    run("d1/x")?;
    let second = run("d2/x");
    assert_eq!(fs::read_dir("dir")?.count(), 1);
    assert_eq!(fs::read(dst)?, b"one");
    assert_eq!(fs::read("d2/x")?, if links { b"one" } else { b"two" });
    if moving {
        assert!(!Path::new("d1/x").try_exists()?);
    } else {
        assert_eq!(fs::read("d1/x")?, b"one");
    }
    let error = second.unwrap_err();
    if links {
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        return Ok(());
    }
    eprintln!("bu-copy: {error}");
    std::process::exit(1)
}

fn overwrite() -> io::Result<()> {
    fs::write("src", "new")?;
    fs::write("dst", "old")?;
    let mut engine = Engine::new(Options {
        overwrite: Overwrite::Interactive,
        ..Options::default()
    });
    assert_eq!(
        engine.run(Path::new("src"), Path::new("dst"), |_| Ok(false))?,
        Outcome::Skipped
    );
    assert_eq!(fs::read("dst")?, b"old");
    fs::hard_link("dst", "alias")?;
    fs::set_permissions("dst", fs::Permissions::from_mode(0o400))?;
    copy(
        Options {
            force: true,
            ..Options::default()
        },
        "src",
        "dst",
    )?;
    assert_eq!(fs::read("alias")?, b"old");
    assert_eq!(fs::read("dst")?, b"new");
    fs::hard_link("src", "same")?;
    assert!(copy(Options::default(), "src", "same").is_err());
    assert_eq!(fs::read("src")?, b"new");
    Ok(())
}

fn ownership() -> io::Result<()> {
    let source = "/etc/passwd";
    let m = fs::metadata(source)?;
    assert_ne!(m.uid(), bu_sys::user_ids().1);
    copy(
        Options {
            preserve: Preserve::BASIC,
            ..Options::default()
        },
        source,
        "out",
    )?;
    let out = fs::metadata("out")?;
    assert_eq!(out.mode() & 0o7777, m.mode() & 0o1777);
    assert_eq!((out.mtime(), out.mtime_nsec()), (m.mtime(), m.mtime_nsec()));
    let mut install = Options::install();
    if let bu_copy::Operation::Install { owner, .. } = &mut install.operation {
        *owner = Some(m.uid());
    }
    assert_eq!(
        copy(install, source, "installed")
            .unwrap_err()
            .raw_os_error(),
        Some(bu_sys::errno::EPERM)
    );
    Ok(())
}

fn rawname() -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let name = |bytes| Path::new(std::ffi::OsStr::from_bytes(bytes));
    let dst = name(b"n\xff");
    fs::write(dst, "v2")?;
    fs::write(name(b"n\xff.~1~"), "v1")?;
    for backup in [Backup::Numbered, Backup::Existing("~".into())] {
        fs::write("src", "v3")?;
        Engine::new(Options {
            backup,
            ..Options::default()
        })
        .run(Path::new("src"), dst, |_| unreachable!())?;
    }
    assert_eq!(fs::read(name(b"n\xff.~1~"))?, b"v1");
    assert_eq!(fs::read(name(b"n\xff.~2~"))?, b"v2");
    assert_eq!(fs::read(name(b"n\xff.~3~"))?, b"v3");
    Ok(())
}

fn special() -> io::Result<()> {
    use std::os::unix::fs::FileTypeExt;
    fs::write("out", "old")?;
    copy(Options::default(), "out", "/dev/null")?;
    copy(Options::default(), "/dev/null", "out")?;
    assert_eq!(fs::metadata("out")?.len(), 0);
    copy(Options::install(), "/dev/null", "installed")?;
    assert_eq!(fs::metadata("installed")?.mode() & 0o777, 0o755);
    fs::create_dir("tree")?;
    bu_sys::make_node(Path::new("tree/pipe"), 0o010600, 0)?;
    copy(Options::recursive(), "tree", "copy")?;
    assert!(fs::metadata("copy/pipe")?.file_type().is_fifo());
    Engine::new(Options::moving()).cross_device(
        Path::new("tree"),
        Path::new("moved"),
        |_| unreachable!(),
    )?;
    assert!(fs::metadata("moved/pipe")?.file_type().is_fifo());
    assert!(!Path::new("tree").exists());
    Ok(())
}

fn siblings() -> io::Result<()> {
    fs::create_dir("tree")?;
    symlink("missing", "tree/b")?;
    fs::write("tree/c", "after")?;
    let err = copy(
        Options {
            follow: Follow::Logical,
            ..Options::recursive()
        },
        "tree",
        "out",
    )
    .unwrap_err();
    assert_eq!(fs::read("out/c")?, b"after");
    assert!(err.to_string().contains("tree/b"));
    Ok(())
}

fn main() -> io::Result<()> {
    let arg = env::args_os().nth(1).unwrap();
    match arg.to_str().unwrap_or_default() {
        "compare" => {
            fs::write("src", "one")?;
            fs::write("dst", "one")?;
            fs::set_permissions("dst", fs::Permissions::from_mode(0o755))?;
            let before = fs::metadata("dst")?.ino();
            let opts = Options {
                compare: true,
                ..Options::install()
            };
            assert_eq!(copy(opts.clone(), "src", "dst")?, Outcome::Skipped);
            assert_eq!(fs::metadata("dst")?.ino(), before);
            fs::write("src", "two")?;
            assert_eq!(copy(opts, "src", "dst")?, Outcome::Done { backup: None });
            assert_eq!(fs::read("dst")?, b"two");
            return Ok(());
        }
        "s/a" => return aliases(),
        "-a" => return overlay(),
        "--backup=numbered" => return repeat_numbered(),
        "d1/x" => return repeated(false),
        "numbered-links" => return numbered_links(),
        "repeat-links" => return repeated(true),
        "archive" => return archive(),
        "siblings" => return siblings(),
        "special" => return special(),
        "rawname" => return rawname(),
        "ownership" => return ownership(),
        "follow" => return follow(),
        "sparse" => return sparse(),
        "move" | "rollback" => return moving(arg == "rollback"),
        "overwrite" => return overwrite(),
        _ => (),
    }
    let mut opts = Options::default();
    match arg.to_str().unwrap_or_default() {
        "-vb" => opts.backup = Backup::from_env(None, None)?,
        "-v" => {
            opts.backup = Backup::from_env(
                env::args_os()
                    .nth(2)
                    .as_deref()
                    .and_then(|v| v.as_encoded_bytes().strip_prefix(b"--backup="))
                    .map(OsStr::from_bytes),
                None,
            )?
        }
        "-vu" => opts.update = true,
        "-vn" => opts.overwrite = Overwrite::NoClobber,
        _ => unreachable!(),
    }
    match copy(opts, "src", "dst")? {
        Outcome::Skipped => assert_eq!(fs::read("dst")?, b"old"),
        Outcome::Done { backup: Some(path) } => {
            assert_eq!(fs::read(&path)?, b"old");
            assert_eq!(fs::read("dst")?, b"new");
            println!("'src' -> 'dst' (backup: {})", bu_quote::diagnostic(&path));
        }
        _ => panic!("unexpected replacement"),
    }
    Ok(())
}
