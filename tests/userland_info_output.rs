//! Build with rustc --edition=2021 -Zon-broken-pipe=error to keep SIGPIPE
//! ignored across exec. Pass the directory of standalone release binaries.
use std::{
    fs::File,
    path::PathBuf,
    process::{Command, Stdio},
};

fn main() {
    let bin = PathBuf::from(std::env::args_os().nth(1).unwrap());
    let mut failures = 0;
    let mut count = 0;
    for name in [
        "chroot",
        "flock",
        "nohup",
        "setsid",
        "stdbuf",
        "timeout",
        "kill",
        "nice",
        "less",
        "more",
        "script",
        "scriptreplay",
        "xz",
        "lzcat",
        "lzma",
        "unlzma",
        "unxz",
        "xzcat",
    ] {
        for option in ["--help", "--version"] {
            let (reader, writer) = std::io::pipe().unwrap();
            drop(reader);
            let mut sinks = vec![("closed pipe", Stdio::from(writer))];
            if cfg!(target_os = "linux") {
                sinks.push((
                    "full device",
                    File::options()
                        .write(true)
                        .open("/dev/full")
                        .unwrap()
                        .into(),
                ));
            }
            for (sink, stdout) in sinks {
                let output = Command::new(bin.join(name))
                    .arg(option)
                    .stdout(stdout)
                    .output()
                    .unwrap();
                count += 1;
                if output.status.code() != Some(1)
                    || !output.stderr.starts_with(format!("{name}: ").as_bytes())
                    || !output.stderr.windows(11).any(|s| s == b"write error")
                {
                    eprintln!("{name} {option} ({sink}) {output:?}");
                    failures += 1;
                }
            }
        }
    }
    println!("{count} checks, {failures} failures");
    assert_eq!(failures, 0);
}
