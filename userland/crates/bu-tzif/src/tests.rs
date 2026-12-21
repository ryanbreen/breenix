use super::*;
#[test]
fn localtime_link_under_output_directory() {
    let root = std::env::temp_dir().join(format!("zic-local-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let file = root.join("zones");
    fs::write(&file, b"Zone Test/East 9 - JST\n").unwrap();
    let rc = zic(
        [
            "zic".into(),
            "-d".into(),
            root.clone().into_os_string(),
            "-l".into(),
            "Test/East".into(),
            file.into_os_string(),
        ]
        .into_iter(),
        "test",
    );
    assert_eq!(rc, ExitCode::SUCCESS);
    let data = fs::read(root.join("localtime")).unwrap();
    assert!(valid(&data));
    assert!(data.ends_with(b"\nJST-9\n"));
    assert_eq!(fs::read(root.join("Test/East")).unwrap(), data);
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn wall_transition_and_future_footer() {
    let mut db = Database::default();
    db.parse(b"Rule X 2000 max - Mar Sun>=8 2 1 D\nRule X 2000 max - Nov Sun>=1 2 0 S\nZone Test/West -5 X E%sT\n").unwrap();
    let z = db.compile(b"Test/West", 2039).unwrap();
    for fat in [false, true] {
        let data = z.encode(fat).unwrap();
        assert!(valid(&data));
        let got = Zone::decode(&data, 2051).unwrap();
        for (year, d) in [(2024, 10), (2050, 13)] {
            let t = midnight(year, 3, d) + 7 * 3600;
            assert_eq!(got.at(t - 1).name, b"EST");
            assert_eq!(got.at(t).name, b"EDT");
            assert_eq!(got.at(t).offset, -14400);
        }
        assert!(!valid(&data[..data.len() - 2]));
    }
}
#[test]
fn invalid_zone_does_not_escape_directory() {
    assert!(Database::default()
        .parse(b"Zone ../outside 0 - UTC\n")
        .is_err());
}
#[test]
fn change_after_epoch_and_byte_name() {
    let mut db = Database::default();
    db.parse(b"Zone Test/\xff 0 - GMT 1970 Jan 1 00:00:01u\n 5:45 - %z\n")
        .unwrap();
    let got = db.compile(b"Test/\xff", 2039).unwrap();
    assert_eq!(got.at(0).name, b"GMT");
    assert_eq!(got.at(1).name, b"+0545");
    assert_eq!(got.tail, "<+0545>-5:45");
}

#[test]
fn fixed_footer_uses_the_final_rule_result() {
    let mut db = Database::default();
    db.parse(
        b"Rule X 2050 only - Mar 1 0 1 D\nRule X 2050 only - Oct 1 0 0 S\nZone West -5 X W%sT\n",
    )
    .unwrap();
    let zone = db.compile(b"West", 2038).unwrap();
    assert_eq!(zone.tail, "WST5");
    assert!(zone.at(midnight(2050, 7, 1)).dst);
}

#[test]
fn standard_time_advance_coincides_with_move_west() {
    let mut db = Database::default();
    db.parse(b"Rule X 2010 only - Mar lastSun 2:00s 1 D\nZone Test/East 4 - OLD 2010 Mar 28 2\n 3 X NEW\n").unwrap();
    let z = db.compile(b"Test/East", 2039).unwrap();
    let t = midnight(2010, 3, 28) - 2 * 3600;
    assert!(!z.at(t - 1).dst);
    assert!(z.at(t).dst);
    assert_eq!(z.at(t).offset, 4 * 3600);
}

#[test]
fn oversized_zone_input_is_rejected() {
    let path = std::env::temp_dir().join(format!("zone-large-{}", std::process::id()));
    fs::File::create_new(&path)
        .unwrap()
        .set_len(16 * 1024 * 1024 + 1)
        .unwrap();
    let result = input(path.as_os_str());
    fs::remove_file(path).unwrap();
    assert!(result.is_err());
}
