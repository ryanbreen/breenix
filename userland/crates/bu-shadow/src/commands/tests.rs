use super::*;

#[test]
fn a_group_admin_cannot_delegate_or_change_another_login() {
    let mut db = Db {
        users: decode(
            b"ann:x:1001:10::/:/bin/sh\nbob:x:1002:10::/:/bin/sh\n",
            "passwd",
        )
        .unwrap(),
        passwords: decode(b"ann:!:1::::::\nbob:!:1::::::\n", "shadow").unwrap(),
        groups: decode(b"staff:x:10:\n", "group").unwrap(),
        secrets: Some(decode(b"staff:!:ann:\n", "gshadow").unwrap()),
    };
    let add = Args(bu_opt::Parsed {
        options: vec![bu_opt::OptionValue {
            name: "add",
            value: Some(OsStr::new("bob")),
        }],
        operands: vec![],
    });
    assert!(groups::manage(&mut db, &add, 1002, b"staff").is_err());
    groups::manage(&mut db, &add, 1001, b"staff").unwrap();
    assert_eq!(db.groups[0][3], b"bob");
    let delegate = Args(bu_opt::Parsed {
        options: vec![bu_opt::OptionValue {
            name: "administrators",
            value: Some(OsStr::new("bob")),
        }],
        operands: vec![OsStr::new("bob")],
    });
    assert!(groups::manage(&mut db, &delegate, 1001, b"staff").is_err());
    assert!(target(&db, &delegate, 1001).is_err());
    let lock = Args(bu_opt::Parsed {
        options: vec![bu_opt::OptionValue {
            name: "delete",
            value: None,
        }],
        operands: vec![],
    });
    assert!(passwords::change(&mut db, &lock, 1001, b"ann").is_err());
    assert_eq!(db.passwords[0][1], b"!");
}
