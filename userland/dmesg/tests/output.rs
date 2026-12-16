use std::{io, os::unix::process::ExitStatusExt, process::Command};

fn saved_log() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_dmesg"));
    cmd.args(["-F", "suite/golden/classic.out"]);
    cmd
}

#[test]
fn closed_reader_stops_the_producer() {
    let (reader, writer) = io::pipe().unwrap();
    drop(reader);
    let out = saved_log().stdout(writer).output().unwrap();
    assert_eq!(out.status.signal(), Some(13), "{out:?}");
    assert!(out.stderr.is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn full_output_is_a_write_error() {
    let full = std::fs::File::options()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let out = saved_log().arg("-r").stdout(full).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stderr, b"dmesg: write error: No space left on device\n");
}
