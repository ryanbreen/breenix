use super::*;
use std::{
    fs,
    os::unix::ffi::OsStrExt,
    os::unix::fs::{symlink, MetadataExt, PermissionsExt},
};

#[test]
fn ex_filter_merges_streams_and_reports_completion() {
    let mut e = Editor::new(Options {
        ex: true,
        ..Default::default()
    });
    e.load(b"doc", b"old\n");
    let mut out = Vec::new();
    e.command(
        br"%!printf 'first\r\n'; printf 'err\r\n' >&2; printf 'last\r.'",
        &mut io::empty(),
        &mut out,
    )
    .unwrap();
    assert_eq!(e.buffer.bytes(), b"first\nerr\nlast\r.\n");
    assert_eq!(out, b"!\n");
    out.clear();
    assert!(e
        .command(b"%!echo bad >&2; exit 1", &mut io::empty(), &mut out)
        .is_err());
    assert!(out.starts_with(b"bad\n"));
}

#[test]
fn ex_cd_protects_modified_relative_path() {
    let mut e = Editor::new(Options {
        ex: true,
        ..Default::default()
    });
    e.load(b"doc", b"original\n");
    let mut out = io::sink();
    e.command(b"a", &mut &b"x\n.\n"[..], &mut out).unwrap();
    // Stay in the test process's directory even if the guard fails.
    let plain = e.command(b"cd .", &mut io::empty(), &mut out);
    let forced = e.command(b"cd! .", &mut io::empty(), &mut out);
    assert_eq!((plain, forced), (Err(MODIFIED), Ok(())));
    e.name = b"/doc".to_vec();
    e.command(b"chdir .", &mut io::empty(), &mut out).unwrap();
}

#[test]
fn ex_requires_force_after_rename_or_in_readonly_mode() {
    // POSIX.1-2024 ex, Write, rules 2 and 5 (including append).
    let path = std::env::temp_dir().join(format!("ex-write-{}", std::process::id()));
    let name = path.as_os_str().as_bytes();
    fs::write(&path, b"old\n").unwrap();
    let mut e = Editor::new(Options {
        ex: true,
        readonly: true,
        ..Default::default()
    });
    let mut out = Vec::new();
    e.buffer.load(b"other\n", false);
    e.file_command(b'f', None, name, false, &mut out).unwrap();
    let appended = e.command(b"write >>", &mut io::empty(), &mut out);
    e.options.readonly = false;
    let renamed = e.command(b"write", &mut io::empty(), &mut out);
    let data = fs::read(&path).unwrap();
    e.command(b"write!", &mut io::empty(), &mut out).unwrap();
    let saved = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    assert!(appended.is_err() && renamed.is_err());
    assert_eq!(data, b"old\n");
    assert_eq!(saved, b"other\n");
}

#[test]
fn history_groups_global_edits_and_preserves_registers() {
    let mut e = Editor::new(Options::default());
    let mut out = Vec::new();
    e.run(
        &mut &b"a\nax\nb\nax\n.\n2ka\n2y\ng/x/d\n1x\nu\nu\n'ap\n,p\nQ\n"[..],
        &mut out,
    )
    .unwrap();
    assert_eq!(out, b"b\nax\nb\nax\n");
    e.buffer.redo().unwrap();
    assert_eq!(e.buffer.bytes(), b"b\n");
    e.buffer.redo().unwrap();
    assert_eq!(e.buffer.bytes(), b"b\nb\n");
}

#[test]
fn empty_matches_advance_one_unit_including_malformed_bytes() {
    let mut e = Editor::new(Options::default());
    let mut out = Vec::new();
    e.run(&mut &b"a\n\xc3\xa9\xff\n.\ns/x*/_/gp\nQ\n"[..], &mut out)
        .unwrap();
    assert_eq!(out, b"_\xc3\xa9_\xff_\n");
}

#[test]
fn failed_stage_and_linked_saves() {
    let dir = std::env::temp_dir().join(format!("bu-lines-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("doc");
    let link = dir.join("alias");
    fs::write(&path, b"old").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    let original = fs::metadata(&path).unwrap();
    let result = file::replace(&path, |f| {
        f.write_all(b"partial")?;
        Err(io::ErrorKind::StorageFull.into())
    });
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::StorageFull);
    assert_eq!(fs::read(&path).unwrap(), b"old");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    symlink("doc", &link).unwrap();
    file::replace(&link, |f| f.write_all(b"saved")).unwrap();
    assert!(link.is_symlink());
    let saved = fs::metadata(&path).unwrap();
    assert_ne!(original.ino(), saved.ino());
    assert_eq!(
        (original.mode(), original.uid(), original.gid()),
        (saved.mode(), saved.uid(), saved.gid())
    );
    fs::hard_link(&path, dir.join("second")).unwrap();
    file::replace(&path, |f| f.write_all(b"x")).unwrap();
    assert_eq!(fs::read(dir.join("second")).unwrap(), b"x");
    assert_eq!(fs::metadata(&link).unwrap().ino(), saved.ino());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn omitted_addresses_follow_the_editor_dialect() {
    for (ex, cmd, expected) in [
        (false, "2,d", "a\nc\nd\n"),
        (false, "2;d", "a\nc\nd\n"),
        (false, ",d", ""),
        (true, ",d", "a\nb\nd\n"),
        (true, "2,d", "a\nd\n"),
        (true, "2;d", "a\nc\nd\n"),
    ] {
        let mut e = Editor::new(Options {
            ex,
            ..Default::default()
        });
        e.buffer.load(b"a\nb\nc\nd\n", false);
        e.buffer.dot = 3;
        e.command(cmd.as_bytes(), &mut io::empty(), &mut io::sink())
            .unwrap();
        assert_eq!(e.buffer.bytes(), expected.as_bytes(), "ex={ex} {cmd}");
    }
}

#[test]
fn writable_file_in_read_only_directory() {
    let dir = std::env::temp_dir().join(format!("bu-save-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("doc");
    fs::write(&path, b"original").unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
    let failed = file::replace(&path, |f| {
        f.write_all(b"partial")?;
        Err(io::ErrorKind::StorageFull.into())
    });
    let after_failure = fs::read(&path).unwrap();
    let saved = file::replace(&path, |f| f.write_all(b"new"));
    let contents = fs::read(&path).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    fs::remove_dir_all(dir).unwrap();
    saved.unwrap();
    assert_eq!(failed.unwrap_err().kind(), io::ErrorKind::StorageFull);
    assert_eq!(after_failure, b"original");
    assert_eq!(contents, b"new");
}

#[test]
fn stream_write_follows_a_device_link() {
    let path = std::env::temp_dir().join(format!("bu-stream-{}", std::process::id()));
    symlink("/dev/null", &path).unwrap();
    let result = file::replace(&path, |f| f.write_all(b"data\n"));
    assert!(path.is_symlink());
    fs::remove_file(path).unwrap();
    result.unwrap();
}

#[test]
fn ed_pipe_status_is_not_a_write_failure() {
    let mut e = Editor::new(Options::default());
    e.buffer.load(b"one\n", false);
    e.run(&mut &b"w !read line; exit 1\n1p\nq\n"[..], &mut io::sink())
        .unwrap();
    assert!(e.quit);
}

#[test]
fn addressed_join_preserves_ed_lines_and_history() {
    let mut e = Editor::new(Options::default());
    e.buffer.load(b"a\nb\nc\n", false);
    e.command(b"2j", &mut io::empty(), &mut io::sink()).unwrap();
    assert!(!e.buffer.modified());
    e.command(b"$j", &mut io::empty(), &mut io::sink()).unwrap();
    e.command(b"1p", &mut io::empty(), &mut io::sink()).unwrap();
    e.command(b"j", &mut io::empty(), &mut io::sink()).unwrap();
    assert_eq!(e.buffer.bytes(), b"ab\nc\n");
}

#[test]
fn bracket_delimiters_are_data_only_in_patterns() {
    let mut e = Editor::new(Options::default());
    e.buffer.load(b"a/b\nc/d\n", false);
    let mut out = Vec::new();
    e.run(
        &mut &b"/[/]/p\n1s/[][:digit:]/]/[/p\ng/[/]/d\nQ\n"[..],
        &mut out,
    )
    .unwrap();
    assert_eq!(out, b"a/b\na[b\n");
    assert_eq!(e.buffer.bytes(), b"a[b\n");
    e.options.ex = true;
    e.command(b"%s/[/|[]/X/|p", &mut io::empty(), &mut out)
        .unwrap();
    assert_eq!(e.buffer.bytes(), b"aXb\n");
}

#[test]
fn global_split_keeps_newlines_in_replacements_only() {
    let mut e = Editor::new(Options::default());
    e.buffer.load(b"one\ntwo\none more\n", false);
    let mut out = Vec::new();
    e.run(&mut &b"g/one/s/one/a\\\nb/\\\np\nQ\n"[..], &mut out)
        .unwrap();
    assert_eq!(out, b"b\nb more\n");
    assert_eq!(e.buffer.bytes(), b"a\nb\ntwo\na\nb more\n");
    e.buffer.undo().unwrap();
    assert_eq!(e.buffer.bytes(), b"one\ntwo\none more\n");
}

#[test]
fn ex_filename_expands_only_unquoted_percent() {
    let mut e = Editor::new(Options {
        ex: true,
        ..Default::default()
    });
    let mut out = Vec::new();
    assert!(e.command(b"f %.bak", &mut io::empty(), &mut out).is_err());
    e.name = b"my doc".to_vec();
    e.command(br"f %.\%.bak", &mut io::empty(), &mut out)
        .unwrap();
    assert_eq!(e.name, b"my doc.%.bak");
}

#[test]
fn ex_replacement_reuses_captures_and_applies_case_escapes() {
    let mut e = Editor::new(Options {
        ex: true,
        ..Default::default()
    });
    e.buffer.load(b"one\nTwo\nthree\n", false);
    for cmd in [
        r"1s/one/[\U&\e]/",
        r"2s/Two/~/",
        r"3s/\(th\)ree/\u\1\LREE\E-\lX-\~/",
    ] {
        e.command(cmd.as_bytes(), &mut io::empty(), &mut io::sink())
            .unwrap();
    }
    assert_eq!(e.buffer.bytes(), b"[ONE]\n[TWO]\nThree-x-~\n");
}
