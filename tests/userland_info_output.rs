//! Build with rustc --edition=2021 -Zon-broken-pipe=error to keep SIGPIPE
//! ignored across exec. Pass the directory of standalone release binaries.
use std::{
    fs::File,
    os::{fd::OwnedFd, unix::process::ExitStatusExt},
    path::PathBuf,
    process::Command,
};

fn main() {
    let bin = PathBuf::from(std::env::args_os().nth(1).unwrap());
    let mut failures = 0;
    let mut count = 0;
    let lock = std::env::temp_dir().join(format!("flock-output-{}", std::process::id()));
    let info = [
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
        "watch",
        "zless",
        "zmore",
    ]
    .into_iter()
    .map(|name| (name, 1))
    // Status 1 from these means a difference or no match.
    .chain(["zcmp", "zdiff", "zegrep", "zfgrep", "zgrep"].map(|name| (name, 2)))
    .flat_map(|(name, status)| ["--help", "--version"].map(|flag| (name, vec![flag], status)))
    .chain([("unzip", vec!["--help"], 2)]);
    let tools = [
        "free", "fuser", "lspci", "lsusb", "pidof", "pmap", "ps", "pstree", "pwdx", "sysctl",
        "uptime", "vmstat",
    ];
    // These link libbreenix, whose raw system calls use Breenix's numbers. Run them on Linux only.
    let breenix = [
        "chrt",
        "deallocvt",
        "dmesg",
        "dumpkeys",
        "fgconsole",
        "hwclock",
        "ionice",
        "ipcrm",
        "ipcs",
        "kbd_mode",
        "killall",
        "loadkeys",
        "lscpu",
        "lsof",
        "openvt",
        "pidwait",
        "pkill",
        "setconsole",
        "setkeycodes",
        "setlogcons",
        "showkey",
        "taskset",
    ];
    let help_only = ["adjtimex", "btest", "fbset", "setfont"];
    let linux = cfg!(target_os = "linux");
    let tools = tools
        .into_iter()
        .chain(breenix.into_iter().filter(|_| linux))
        .flat_map(|name| ["--help", "--version"].map(|flag| (name, vec![flag], 1)))
        .chain(
            help_only
                .into_iter()
                .filter(|_| linux)
                .map(|name| (name, vec!["--help"], 1)),
        );
    // These select the default SIGPIPE action, so a closed pipe ends them with the signal.
    let signalled = [
        "dmesg",
        "fgconsole",
        "free",
        "fuser",
        "lsof",
        "pmap",
        "ps",
        "pstree",
        "pwdx",
        "uptime",
        "vmstat",
    ];
    File::create_new(&lock).unwrap();
    // A failed timing report must still let the locked command run.
    let ordinary = [
        ("nice", vec![], 1),
        (
            "flock",
            vec!["--verbose", lock.to_str().unwrap(), "sh", "-c", "exit 37"],
            37,
        ),
    ];
    for (name, args, expected) in ordinary.into_iter().chain(info).chain(tools) {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let mut sinks = vec![("closed pipe", OwnedFd::from(writer))];
        // std reports success for a read-only stdout, and flock writes its timing through std.
        if name != "flock" || expected == 1 {
            sinks.push(("read-only", File::open("/dev/null").unwrap().into()));
        }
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
            let killed = sink == "closed pipe" && signalled.contains(&name);
            // With stderr on the same sink the diagnostic is lost. Check the status.
            let shared = Command::new(bin.join(name))
                .args(&args)
                .stdout(stdout.try_clone().unwrap())
                .stderr(stdout.try_clone().unwrap())
                .status()
                .unwrap();
            count += 1;
            if killed && shared.signal() != Some(13) || !killed && shared.code() != Some(expected) {
                eprintln!("{name} {args:?} ({sink} for both outputs) {shared:?}");
                failures += 1;
            }
            let output = Command::new(bin.join(name))
                .args(&args)
                .stdout(stdout)
                .output()
                .unwrap();
            count += 1;
            if killed {
                if output.status.signal() != Some(13) {
                    eprintln!("{name} {args:?} ({sink}) {output:?}");
                    failures += 1;
                }
                continue;
            }
            if output.status.code() != Some(expected)
                || !output.stderr.starts_with(format!("{name}: ").as_bytes())
                || !output.stderr.windows(11).any(|s| s == b"write error")
            {
                eprintln!("{name} {args:?} ({sink}) {output:?}");
                failures += 1;
            }
        }
    }
    std::fs::remove_file(lock).unwrap();
    println!("{count} checks, {failures} failures");
    assert_eq!(failures, 0);
}
