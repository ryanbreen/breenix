use bu_utmp::{append, read, update, Layout, Record};
#[test]
fn native_fixture_and_other_word_size() {
    let bytes = include_bytes!("../suite/inputs/roundtrip.in");
    let rows = read(bytes).unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[1].seconds, 1704070800);
    assert_eq!(rows[1].micros, 123456);
    let small = rows[1].encode(Layout::Compat).unwrap();
    assert_eq!(&small[340..344], &1704070800_i32.to_le_bytes());
    assert_eq!(read(&small).unwrap(), rows[1..2]);
    assert!(read(&bytes[..1599]).is_err());
}
#[test]
fn replacement_preserves_other_ids_and_sparse_logins() {
    let root = std::env::temp_dir().join(format!("utmp-test-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let path = root.join("live");
    let mut row = Record {
        kind: 7,
        id: *b"x\0ab",
        user: vec![255; 32],
        ..Default::default()
    };
    append(&path, &row).unwrap();
    let first = row.clone();
    row.id[3] = b'c';
    update(&path, &row).unwrap();
    row.kind = 8;
    update(&path, &row).unwrap();
    assert_eq!(read(&std::fs::read(path).unwrap()).unwrap(), [first, row]);
    let path = root.join("log");
    let login = bu_utmp::LastLogin {
        seconds: 123,
        line: b"tty42".to_vec(),
        host: vec![255],
    };
    login.store(&path, 200).unwrap();
    let mut file = std::fs::File::open(path).unwrap();
    assert_eq!(bu_utmp::LastLogin::load(&mut file, 199).unwrap().seconds, 0);
    assert_eq!(bu_utmp::LastLogin::load(&mut file, 200).unwrap(), login);
    std::fs::remove_dir_all(root).unwrap();
}
