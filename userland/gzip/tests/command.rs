use std::os::unix::process::ExitStatusExt;
use std::process::Command;

#[test]
fn closed_pipe_stops_the_producer_silently() {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let output = Command::new(env!("CARGO_BIN_EXE_gzip"))
        .arg("-c")
        .stdout(writer)
        .output()
        .unwrap();
    assert_eq!(output.status.signal(), Some(13), "{output:?}");
    assert!(output.stderr.is_empty());
}
