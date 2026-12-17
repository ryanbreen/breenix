#![cfg(target_os = "linux")]

use std::process::Command;

#[test]
fn realtime_deadline_signals() {
    // The pinned Linux runtime reserves 32 through 34. Include the next
    // signal and check delivery with -p as well as the normal expiry status.
    for (signal, preserve) in [(32, true), (33, true), (34, true), (35, true), (34, false)] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_timeout"));
        if preserve {
            cmd.arg("-p");
        }
        let output = cmd
            .args(["-s", &signal.to_string(), "0.01", "/bin/sleep", "3"])
            .output()
            .unwrap();
        let expected = if preserve { 128 + signal } else { 124 };
        assert_eq!(output.status.code(), Some(expected), "{cmd:?}: {output:?}");
    }
}
