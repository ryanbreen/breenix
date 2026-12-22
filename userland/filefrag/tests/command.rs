use std::process::{Command, Output};

const USAGE: &str = "Usage: filefrag [-b[SIZE]] [-BeEkPsvVxX] FILE...\n";

fn filefrag(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_filefrag")).args(args).output().unwrap()
}

// The usage line is this command's own, so these refusals are checked here
// rather than against reference goldens.
#[test]
fn refusals_print_this_commands_usage() {
    for (args, stderr) in [
        (&["-b2G", "f"][..], format!("filefrag: blocksize 2147483648 over 1GB\n{USAGE}")),
        (&[][..], USAGE.to_string()),
        (&["-q", "f"][..], format!("filefrag: invalid option -- 'q'\n{USAGE}")),
    ] {
        let out = filefrag(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert_eq!(String::from_utf8_lossy(&out.stderr), stderr, "{args:?}");
    }
}

// -x asks for the extended attributes' blocks. FIBMAP maps only data, so
// where FIEMAP cannot answer, -x reports FIEMAP's refusal (as the
// reference does) rather than counting the data's blocks.
#[test]
fn xattr_never_falls_back_to_the_data_map() {
    let path = std::env::temp_dir().join(format!("filefrag-xattr-{}", std::process::id()));
    std::fs::write(&path, "data\n").unwrap();
    let name = path.to_str().unwrap();
    let out = filefrag(&["-x", name]);
    let plain = filefrag(&[name]);
    std::fs::remove_file(&path).unwrap();
    let text = String::from_utf8_lossy(&out.stderr).into_owned();
    if out.status.success() {
        // FIEMAP answered for the attributes.
        assert!(String::from_utf8_lossy(&out.stdout).contains(" found\n"));
        return;
    }
    assert!(text.starts_with(&format!("{name}: FS_IOC_FIEMAP: ")), "{text}");
    assert!(text.ends_with("\n "), "{text:?}");
    assert!(!text.contains("FIBMAP"), "{text}");
    // Without -x the data map may still fall back to FIBMAP.
    if !plain.status.success() {
        assert!(String::from_utf8_lossy(&plain.stderr).contains("FIBMAP"));
    }
}
