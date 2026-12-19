use super::*;
#[test]
fn client_requests() {
    assert_eq!(request(b"0").unwrap(), "shutdown halt");
    assert_eq!(request(b"6").unwrap(), "shutdown reboot");
    assert_eq!(request(b"q").unwrap(), "reload");
    assert_eq!(request(b"s").unwrap(), "runlevel S");
    assert_eq!(request(b"4").unwrap(), "runlevel 4");
    assert!(request(b"6\n").is_err());
}

#[test]
fn login_history() {
    let dir = std::env::temp_dir().join(format!("init-records-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let live = dir.join("utmp");
    let history = dir.join("wtmp");
    let files = Records {
        live: &live,
        history: &history,
    };
    files.boot().unwrap();
    files.level(0, b'3').unwrap();
    for pid in [77, 78] {
        db::append(
            &live,
            &db::Record {
                kind: db::USER,
                pid,
                id: [pid as u8, 0, 0, 0],
                user: vec![255],
                line: b"tty".to_vec(),
                ..Default::default()
            },
        )
        .unwrap();
    }
    // A reader can lock either public file. Bound the wait even on regression.
    for path in [&live, &history] {
        use std::os::fd::AsFd;
        let reader = std::fs::File::open(path).unwrap();
        bu_sys::lock_exclusive(reader.as_fd()).unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let _ = rx.recv_timeout(std::time::Duration::from_secs(2));
                drop(reader);
            });
            let result = files.sweep(|pid| pid == 77);
            drop(tx);
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::WouldBlock);
        });
    }
    files.sweep(|pid| pid == 77).unwrap();
    files.sweep(|pid| pid == 77).unwrap();
    files.level(b'3', b'6').unwrap();
    files.shutdown().unwrap();
    let rows = db::read(&std::fs::read(live).unwrap()).unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[1].pid, 0x3336);
    assert_eq!(rows[2].kind, db::DEAD);
    assert!(rows[2].user.is_empty());
    assert_eq!(rows[3].user, [255]);
    let log = db::read(&std::fs::read(history).unwrap()).unwrap();
    assert_eq!(
        log.iter().map(|r| r.kind).collect::<Vec<_>>(),
        [2, 1, 8, 1, 1]
    );
    assert_eq!(log[4].user, b"shutdown");
    std::fs::remove_dir_all(dir).unwrap();
}
