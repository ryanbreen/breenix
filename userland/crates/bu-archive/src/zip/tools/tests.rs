use super::*;
use std::io::Cursor;

#[test]
fn funzip_reads_stored_file_on_stdout() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../zip/suite/inputs/stream.in");
    let expected = fs::read(&path).unwrap();
    assert!(expected.len() > 65536);
    let item = Item::new(b"data".to_vec(), Input::File(path), 0o100644, 946684800, 0).unwrap();
    let mut archive = Archive {
        items: vec![item],
        ..Default::default()
    };
    let mut bytes = Vec::new();
    archive
        .write(record::Output::Stream(&mut bytes), &[0])
        .unwrap();
    let mut decoded = Vec::new();
    bu_flate::first_member(
        &mut bytes.as_slice(),
        &mut decoded,
        &mut bu_flate::Work::default(),
    )
    .unwrap();
    assert_eq!(decoded, expected);
}

#[test]
fn edit_and_extract_binary_member() {
    let input = b"test\xff\0".repeat(300);
    let item = Item::new(
        b"bin\xfe".to_vec(),
        Input::Bytes(input.clone()),
        0o100644,
        946684800,
        6,
    )
    .unwrap();
    assert_eq!(item.entry.method, 8);
    let mut archive = Archive {
        items: vec![item],
        ..Default::default()
    };
    archive.edit(b"@ bin\xfe\n@=new\xff\nline\n@ (comment above this line)\n@ (zip file comment below this line)\nnote\n").unwrap();
    let mut buffer = Vec::new();
    archive
        .write(record::Output::Stream(&mut buffer), &[0])
        .unwrap();
    let mut source = Cursor::new(buffer);
    let mut work = Work {
        limit: u64::MAX,
        steps: 0,
    };
    let dir = directory::Directory::read(&mut source, &mut work).unwrap();
    assert_eq!(dir.comment, b"note");
    let member = &dir.entries[0];
    assert_eq!(member.method, 8);
    assert_eq!(member.name, b"new\xff");
    assert_eq!(member.comment, b"line");
    let mut output = Vec::new();
    member.decode(&mut source, &mut output, &mut work).unwrap();
    assert_eq!(output, input);
}

#[test]
fn a_set_of_files_is_placed_whole_or_not_at_all() {
    let dir = std::env::temp_dir().join(format!("zip-place-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let set = |names: [&str; 3]| {
        names.map(|name| {
            let staged = dir.join(name.replace('/', "-") + ".new");
            let (guard, mut file) = bu_sys::ScratchFile::create(staged).unwrap();
            file.write_all(b"new").unwrap();
            (guard, dir.join(name))
        })
    };
    let names = || {
        let entries = fs::read_dir(&dir).unwrap();
        let mut names: Vec<_> = entries.map(|e| e.unwrap().file_name()).collect();
        names.sort();
        names
    };
    fs::write(dir.join("a"), b"old").unwrap();
    // The third name lies in a directory that is missing.
    assert!(volumes::place(set(["a", "b", "absent/c"]).into()).is_err());
    assert_eq!(names(), ["a"]);
    assert_eq!(fs::read(dir.join("a")).unwrap(), b"old");
    volumes::place(set(["a", "b", "c"]).into()).unwrap();
    assert_eq!(names(), ["a", "b", "c"]);
    assert_eq!(fs::read(dir.join("a")).unwrap(), b"new");
    fs::remove_dir_all(&dir).unwrap();
}
