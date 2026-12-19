use super::*;
#[test]
fn only_other_user_sessions() {
    let options = Options::parse(
        ["-15", "-o", "4,5", "-o", "6"]
            .into_iter()
            .map(OsString::from),
    )
    .unwrap();
    let root = std::env::temp_dir().join(format!("killall5-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    for (pid, sid, flags) in [
        (1, 1, 0),
        (2, 1, 0x200000),
        (3, 3, 0),
        (8, 3, 0),
        (4, 4, 0),
        (5, 4, 0),
        (6, 4, 0),
        (7, 4, 0),
    ] {
        let dir = root.join(format!("proc/{pid}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("stat"),
            format!("{pid} (name ) here) S 1 1 {sid} 0 0 {flags}"),
        )
        .unwrap();
    }
    let mut calls = vec![];
    assert_eq!(
        options
            .send(&Proc::new(&root), 3, |p, s| {
                calls.push((p, s));
                Ok(())
            })
            .unwrap(),
        0
    );
    assert_eq!(calls, [(7, 15)]);
    std::fs::remove_dir_all(root).unwrap();
}
