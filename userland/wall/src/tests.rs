use super::*;

#[test]
fn command_delivers_words_stdin_and_file_to_a_private_pty() {
    use std::os::fd::AsRawFd;
    let (mut master, slave) = bu_sys::process::terminal_pair().unwrap();
    let line = bu_sys::identity::session::terminal_name(slave.as_raw_fd()).unwrap();
    let record = db::Record {
        kind: db::USER,
        user: b"fixture".to_vec(),
        line: OsStr::new(&line).as_bytes().to_vec(),
        ..Default::default()
    };
    let (file, _) = tty::terminal(&record, true).unwrap();
    send(file, b"announcement\xff", Duration::from_secs(1)).unwrap();
    bu_sys::nonblocking(master.as_fd()).unwrap();
    let mut bytes = [0; 13];
    master.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, b"announcement\xff");

    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/suite/inputs/stdin.in");
    for (args, input, expected) in [
        (vec!["-n", "announcement"], "", "announcement"),
        (vec!["--nobanner"], "standard input\n", "standard input"),
        (vec!["-n", path], "", "first\nsecond"),
    ] {
        let args: Vec<_> = args.into_iter().map(OsString::from).collect();
        let records = || Ok(vec![record.clone()]);
        assert_eq!(
            run(&args, input.as_bytes(), true, false, records),
            ExitCode::SUCCESS
        );
        let mut output = Vec::new();
        let mut buf = [0; 512];
        loop {
            match master.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => output.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("{e}"),
            }
        }
        let rows: Vec<_> = std::str::from_utf8(&output)
            .unwrap()
            .lines()
            .map(str::trim_end)
            .filter(|s| !s.is_empty())
            .collect();
        assert_eq!(rows.join("\n"), expected);
    }
}

#[test]
fn banner_privilege_and_terminal_lines() {
    let body = [b"a".repeat(78), b"\xffb\n\x1b".to_vec()].concat();
    let msg = render(&body, true, true);
    assert!(!msg.windows(9).any(|s| s == b"Broadcast"));
    let rows: Vec<_> = msg
        .split(|&b| b == b'\n')
        .filter(|s| !s.is_empty())
        .collect();
    assert!(rows.iter().all(|s| s.len() == 80 && s[79] == b'\r'));
    assert!(rows.iter().any(|s| s[78] == b'\\'));
    assert!(rows.iter().any(|s| s.starts_with(b"377b ")));
    assert!(rows.iter().any(|s| s.starts_with(b"^[ ")));
    assert!(render(b"x", true, false)
        .windows(9)
        .any(|s| s == b"Broadcast"));
}

#[test]
fn wraps_at_terminal_columns_without_splitting_scalars() {
    let body = [b"a".repeat(78), "界é".as_bytes().to_vec()].concat();
    let output = render(&body, true, true);
    let expected = format!("{} \r\n界é{}\r\n", "a".repeat(78), " ".repeat(76));
    assert!(output
        .windows(expected.len())
        .any(|s| s == expected.as_bytes()));
}

#[test]
fn elevated_file_access_is_refused() {
    let path = OsStr::new(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
    assert!(message(&[path], true, io::empty()).is_err());
    assert_eq!(
        message(&[path], false, io::empty()).unwrap(),
        include_bytes!("../Cargo.toml")
    );
    assert_eq!(
        message(&[OsStr::from_bytes(b"\xff"), path], true, io::empty()).unwrap(),
        [b"\xff ".as_slice(), path.as_bytes()].concat()
    );
}

#[test]
fn stopped_terminals_delay_neither_the_others_nor_each_other() {
    use std::os::fd::AsRawFd;
    let pairs: Vec<_> = (0..3)
        .map(|_| bu_sys::process::terminal_pair().unwrap())
        .collect();
    let records: Vec<_> = pairs
        .iter()
        .map(|(_, slave)| {
            let line = bu_sys::identity::session::terminal_name(slave.as_raw_fd()).unwrap();
            db::Record {
                kind: db::USER,
                user: b"fixture".to_vec(),
                line: OsStr::new(&line).as_bytes().to_vec(),
                ..Default::default()
            }
        })
        .collect();
    // The first two have no reader, so they stop accepting output.
    for record in &records[..2] {
        let (mut file, _) = tty::terminal(record, true).unwrap();
        while file.write(&[b'x'; 64]).is_ok() {}
    }
    let start = Instant::now();
    let wall = std::thread::spawn(move || {
        let args = ["-n", "-t", "2", "announcement"].map(OsString::from);
        run(&args, io::empty(), true, false, || Ok(records))
    });
    let ready = bu_sys::terminal::poll_terminal(pairs[2].0.as_fd(), None, false, 1000);
    assert!(ready.unwrap().0);
    assert_eq!(wall.join().unwrap(), ExitCode::SUCCESS);
    // Each has its own two seconds, and they pass together.
    let elapsed = start.elapsed();
    assert!((2..4).contains(&elapsed.as_secs()), "{elapsed:?}");
}
