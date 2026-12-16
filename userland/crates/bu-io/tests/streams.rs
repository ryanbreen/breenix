//! Observe bytes before the callback finishes and compare read-ahead offsets.
use std::{
    fs::File,
    io::{Read, Seek, Write},
    os::fd::AsFd,
    process::Command,
};
#[test]
fn stream_boundaries() {
    if std::env::var_os("BU_STREAM_CHILD").is_some() {
        let mut input = bu_io::stdin().unwrap();
        let mut byte = [0];
        input.read_exact(&mut byte).unwrap();
        let mut copy = File::from(std::io::stdin().as_fd().try_clone_to_owned().unwrap());
        assert_eq!(copy.stream_position().unwrap(), 1);
        let mut bulk = [0; 64];
        assert_eq!(input.read(&mut bulk).unwrap(), bulk.len());
        let mut err = bu_io::stderr().unwrap();
        err.write_all(b"err").unwrap();
        bu_io::stdout(|out| {
            out.write_all(b"first\npending")?;
            // Exit without destructors to observe exactly what has reached each fd.
            std::process::exit(0)
        })
        .unwrap();
        return;
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "stream_boundaries", "--nocapture"])
        .stdin(File::open("Cargo.toml").unwrap())
        .env("BU_STREAM_CHILD", "1")
        .env("_STDBUF_I", "0")
        .env("_STDBUF_O", "L")
        .env("_STDBUF_E", "32")
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    assert!(output.stdout.ends_with(b"first\n"), "{:?}", output.stdout);
    assert!(output.stderr.is_empty());
}
