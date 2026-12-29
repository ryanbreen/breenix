//! Suite adapter: run one demo from the scripts of this tree, not the installed ones.
//! The image carries the scripts and leaves this program out.
#![forbid(unsafe_code)]
use std::os::unix::{fs::OpenOptionsExt, process::CommandExt};
use std::{env, fs, io::Write, process::Command};

macro_rules! scripts {
    ($($name:literal)*) => {
        [$(($name, include_bytes!(concat!("../../scripts/", $name)).as_slice())),*]
    };
}

fn main() {
    let dir = env::current_dir().unwrap().join("scripts");
    fs::create_dir(&dir).unwrap();
    for (name, text) in scripts!("lib.sh" "demos" "demo-backup" "demo-compress" "demo-dashboard"
        "demo-disk" "demo-jq" "demo-logs" "demo-network" "demo-patch" "demo-signals" "demo-text"
        "demo-tmux" "demo-users")
    {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(if name == "lib.sh" { 0o644 } else { 0o755 })
            .open(dir.join(name))
            .and_then(|mut file| file.write_all(text))
            .unwrap();
    }
    let mut args = env::args_os().skip(1);
    let name = args.next().expect("a script name");
    panic!("{}", Command::new(dir.join(name)).args(args).exec());
}
