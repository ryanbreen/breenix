//! The suite's `kibibytes` golden accepts any block count, because file
//! systems allocate differently. This checks the unit: the reference prints 4
//! for `-sk` and 8 for `-s --block-size=512` on that case's file.
use std::{fs, io::Write, os::unix::fs::MetadataExt, path::Path, process::Command};

fn blocks(dir: &Path, options: &[&str]) -> u64 {
    let output = Command::new(env!("CARGO_BIN_EXE_ls"))
        .args(options)
        .arg("big")
        .current_dir(dir)
        .env("LS_BLOCK_SIZE", "human-readable")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    let count = text.strip_suffix(" big\n").unwrap();
    count.parse().unwrap()
}

#[test]
fn k_counts_kibibytes() {
    let dir = std::env::temp_dir().join(format!("ls-block-unit-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let mut file = fs::File::create(dir.join("big")).unwrap();
    file.write_all(&[b'x'; 1536]).unwrap();
    // Some file systems allocate blocks only when they write the data out.
    file.sync_all().unwrap();
    let sectors = file.metadata().unwrap().blocks();
    let counts = [
        blocks(&dir, &["-sk"]),
        blocks(&dir, &["-s", "--block-size=512"]),
    ];
    fs::remove_dir_all(&dir).unwrap();
    assert!(sectors > 1);
    assert_eq!(counts, [sectors.div_ceil(2), sectors]);
}
