//! What the suites cannot capture: text that names this program, frames that
//! depend on the encoder and on a second file, holes in a restored file, and
//! refusals where the reference loses data.
use std::{
    fs,
    io::Write,
    os::unix::fs::{symlink, MetadataExt},
    path::PathBuf,
    process::{Command, Output, Stdio},
};

struct Scratch(PathBuf);
impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("zstd-{name}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn zstd(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_zstd"));
        cmd.env_remove("ZSTD_CLEVEL").env_remove("ZSTD_NBTHREADS");
        cmd.args(args).current_dir(&self.0).output().unwrap()
    }
    fn write(&self, name: &str, data: &[u8]) {
        fs::write(self.0.join(name), data).unwrap();
    }
    fn read(&self, name: &str) -> Vec<u8> {
        fs::read(self.0.join(name)).unwrap()
    }
    fn exists(&self, name: &str) -> bool {
        self.0.join(name).symlink_metadata().is_ok()
    }
    fn directories(&self, names: &[&str]) {
        for name in names {
            fs::create_dir(self.0.join(name)).unwrap();
        }
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn numbered(lines: std::ops::Range<u32>) -> Vec<u8> {
    let line = |n: u32| {
        format!(
            "line {n} of the sample, {}\n",
            n.wrapping_mul(2654435761) >> 7
        )
    };
    lines.map(line).collect::<String>().into_bytes()
}

#[test]
fn a_verbose_listing_describes_each_file() {
    let dir = Scratch::new("list");
    dir.write("text", b"Three\nfour\nTHREE\n");
    assert!(dir.zstd(&["-q", "text"]).status.success());
    let out = dir.zstd(&["-lv", "text.zst"]);
    // zstd 1.5.7 prints the same after a line with its own version.
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "text.zst \n# Zstandard Frames: 1\nDictID: 0\nWindow Size: 17 B (17 B)\n\
         Compressed Size: 30 B (30 B)\nDecompressed Size: 17 B (17 B)\nRatio: 0.5667\n\
         Check: XXH64 5fefd3ab\n\n"
    );
}

#[test]
fn an_older_version_makes_a_small_patch() {
    let dir = Scratch::new("patch");
    let old = numbered(0..60_000);
    let new = [&old[..700_000], b"a new line\n", &old[700_000..]].concat();
    dir.write("old", &old);
    dir.write("new", &new);
    for option in ["--patch-from=old", "-Dold"] {
        // -D takes the next argument.
        let with: Vec<&str> = match option {
            "-Dold" => vec!["-D", "old", "--long"],
            _ => vec![option],
        };
        let args = [&["-q", "-f", "new", "-o", "patch"], &with[..]].concat();
        assert!(dir.zstd(&args).status.success());
        assert!(
            fs::metadata(dir.0.join("patch")).unwrap().len() < 5000,
            "{option}"
        );
        assert!(dir.zstd(&[&["-dc", "patch"], &with[..]].concat()).stdout == new);
        assert_eq!(dir.zstd(&["-dc", "patch"]).status.code(), Some(1));
    }
}

#[test]
fn zeros_become_holes_unless_told_otherwise() {
    let dir = Scratch::new("sparse");
    let size = 40 << 20;
    let mut data = vec![0; size];
    data[0] = 1;
    data[size - 1] = 1;
    dir.write("data", &data);
    assert!(dir.zstd(&["-q", "data"]).status.success());
    for (option, holes) in [("--sparse", true), ("--no-sparse", false)] {
        assert!(dir.zstd(&["-dqf", option, "data.zst"]).status.success());
        let stored = fs::metadata(dir.0.join("data")).unwrap().blocks() * 512;
        assert_eq!(stored < size as u64 / 2, holes, "{option} {stored}");
        assert!(fs::read(dir.0.join("data")).unwrap() == data);
    }
}

#[test]
fn a_bad_option_is_followed_by_help_unless_quiet() {
    let dir = Scratch::new("usage");
    let text = |args: &[&str]| String::from_utf8(dir.zstd(args).stderr).unwrap();
    assert!(text(&["--nosuch"]).starts_with("Incorrect parameter: --nosuch \nUsage: zstd "));
    assert_eq!(
        text(&["-q", "--nosuch"]),
        "Incorrect parameter: --nosuch \n"
    );
}

#[test]
fn a_failed_join_keeps_the_previous_output() {
    let dir = Scratch::new("join");
    dir.write("first", b"first\n");
    dir.write("result", b"earlier\n");
    let out = dir.zstd(&["-f", "-o", "result", "first", "absent"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(dir.read("result"), b"earlier\n");
    let out = dir.zstd(&["-f", "-o", "new", "absent", "first"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(!dir.exists("new"));
}

#[test]
fn an_output_never_replaces_an_input() {
    let dir = Scratch::new("input");
    dir.write("log", b"today\n");
    dir.write("log.zst", b"yesterday\n");
    symlink("log.zst", dir.0.join("link")).unwrap();
    for args in [
        &["log", "log.zst"][..],
        &["log", "link"],
        // This one is skipped.
        &["--exclude-compressed", "log", "./log.zst"],
        &["-o", "log.zst", "-D", "log.zst", "log"],
    ] {
        let out = dir.zstd(&[&["-f", "--rm"], args].concat());
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert_eq!(dir.read("log"), b"today\n");
        // A later input is still converted, and then its own result holds it.
        for made in ["log.zst.zst", "link.zst"] {
            if dir.exists(made) {
                assert_eq!(dir.zstd(&["-dc", made]).stdout, b"yesterday\n");
                fs::remove_file(dir.0.join(made)).unwrap();
            }
        }
        if !dir.exists("log.zst") {
            dir.write("log.zst", b"yesterday\n");
        }
        if !dir.exists("link") {
            symlink("log.zst", dir.0.join("link")).unwrap();
        }
        assert_eq!(dir.read("log.zst"), b"yesterday\n");
    }
    // An input that is done has left its name free.
    assert!(dir.zstd(&["-f", "--rm", "log.zst", "log"]).status.success());
    assert_eq!(dir.zstd(&["-dc", "log.zst"]).stdout, b"today\n");
    assert_eq!(dir.zstd(&["-dc", "log.zst.zst"]).stdout, b"yesterday\n");
}

#[test]
fn an_output_never_replaces_an_earlier_one() {
    let dir = Scratch::new("shared");
    dir.directories(&["a", "b", "out", "case"]);
    dir.write("case/log", b"");
    let same = dir.exists("case/LOG");
    dir.write("a/log", b"first\n");
    for (other, clash) in [("b/log", true), ("b/LOG", same)] {
        dir.write(other, b"second\n");
        let args = ["-f", "--rm", "--output-dir-flat=out", "a/log", other];
        let out = dir.zstd(&args);
        assert_eq!(out.status.code(), Some(i32::from(clash)), "{other}");
        // The first input is converted, and the second one stays.
        assert!(!dir.exists("a/log"));
        assert_eq!(dir.zstd(&["-dc", "out/log.zst"]).stdout, b"first\n");
        assert_eq!(dir.exists(other), clash);
        fs::remove_file(dir.0.join("out/log.zst")).unwrap();
        dir.write("a/log", b"first\n");
        if clash {
            fs::remove_file(dir.0.join(other)).unwrap();
        }
    }
}

#[test]
fn an_output_is_never_its_own_temporary_file() {
    let dir = Scratch::new("reserved");
    dir.directories(&["case"]);
    dir.write("case/log", b"");
    let same = dir.exists("case/LOG");
    // The shell's process becomes zstd's, so $$ is the number in the name.
    for (name, clash) in [(".zstd-", true), (".ZSTD-", same)] {
        dir.write("report", b"first\n");
        let script = format!("exec \"$0\" -f --rm -o {name}$$ report");
        let out = Command::new("/bin/sh")
            .args(["-c", &script, env!("CARGO_BIN_EXE_zstd")])
            .current_dir(&dir.0)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(i32::from(clash)), "{name}");
        assert_eq!(dir.exists("report"), clash);
        // The directory, and either the input or its output.
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 2);
    }
}

#[test]
fn removal_waits_for_an_output_in_place() {
    let dir = Scratch::new("removal");
    dir.directories(&["blocked.zst"]);
    dir.write("blocked", b"first\n");
    dir.write("good", b"second\n");
    symlink("/dev/null", dir.0.join("device.zst")).unwrap();
    dir.write("device", b"third\n");
    let out = dir.zstd(&["-f", "--rm", "good", "blocked", "device"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(dir.read("blocked"), b"first\n");
    // The file before the failure is done, and a device keeps nothing.
    assert!(!dir.exists("good"));
    assert_eq!(dir.zstd(&["-dc", "good.zst"]).stdout, b"second\n");
    assert_eq!(dir.read("device"), b"third\n");
}

#[test]
fn removal_keeps_the_dictionary() {
    let dir = Scratch::new("dictionary");
    dir.directories(&["data"]);
    let words = numbered(0..50);
    dir.write("data/dict", &words);
    dir.write("data/log", &words[100..]);
    let out = dir.zstd(&["-r", "--rm", "-D", "data/dict", "data"]);
    assert_eq!(out.status.code(), Some(1));
    let said = b"zstd: cannot use data/dict as an input file and dictionary \n";
    assert!(out.stderr.starts_with(said));
    assert_eq!(dir.read("data/dict"), words);
    assert!(!dir.exists("data/dict.zst") && !dir.exists("data/log"));
    let back = dir.zstd(&["-dc", "-D", "data/dict", "data/log.zst"]);
    assert_eq!(back.stdout, words[100..]);
    // A frame can be the dictionary of another one.
    fs::rename(dir.0.join("data/log.zst"), dir.0.join("frame.zst")).unwrap();
    let args = ["-d", "--rm", "-D", "frame.zst", "frame.zst"];
    assert_eq!(dir.zstd(&args).status.code(), Some(1));
    assert!(dir.exists("frame.zst"));
}

#[test]
fn data_after_a_gzip_stream_is_an_error() {
    let dir = Scratch::new("trailing");
    dir.write("log", b"first\n");
    assert!(dir.zstd(&["--format=gzip", "--rm", "log"]).status.success());
    let mut data = dir.read("log.gz");
    data.extend(b"more data");
    dir.write("log.gz", &data);
    let out = dir.zstd(&["-d", "--rm", "log.gz"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stderr, b"zstd: log.gz: unsupported format \n");
    assert_eq!(dir.read("log.gz"), data);
    assert!(!dir.exists("log"));
}

#[test]
fn removal_keeps_a_file_that_changed_after_it_was_read() {
    let dir = Scratch::new("rotated");
    // zstd reads a pipe until it is closed, which leaves time for the change.
    let made = Command::new("mkfifo").arg(dir.0.join("log")).status();
    assert!(made.unwrap().success());
    let zstd = Command::new(env!("CARGO_BIN_EXE_zstd"))
        .args(["-f", "--rm", "log"])
        .current_dir(&dir.0)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut pipe = fs::File::create(dir.0.join("log")).unwrap();
    pipe.write_all(b"first\n").unwrap();
    fs::rename(dir.0.join("log"), dir.0.join("log.1")).unwrap();
    dir.write("log", b"second\n");
    drop(pipe);
    let out = zstd.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(dir.read("log"), b"second\n");
    assert_eq!(dir.zstd(&["-dc", "log.zst"]).stdout, b"first\n");
}

#[test]
fn mirrored_outputs_stay_in_the_chosen_directory() {
    let dir = Scratch::new("mirror");
    dir.directories(&["d", "d/e", "other", "real"]);
    dir.write("d/name", b"first\n");
    dir.write("d/e/name", b"second\n");
    symlink("real", dir.0.join("out")).unwrap();
    symlink("../other", dir.0.join("real/d")).unwrap();
    let args = [
        "-f",
        "--rm",
        "--output-dir-mirror=out",
        "d/name",
        "d/e/name",
    ];
    assert_eq!(dir.zstd(&args).status.code(), Some(1));
    assert_eq!(fs::read_dir(dir.0.join("other")).unwrap().count(), 0);
    assert!(dir.exists("d/name") && dir.exists("d/e/name"));

    // The chosen directory can be a link itself.
    fs::remove_file(dir.0.join("real/d")).unwrap();
    assert!(dir.zstd(&args).status.success());
    assert!(dir.exists("real/d/name.zst") && dir.exists("real/d/e/name.zst"));
}

#[test]
fn an_output_directory_does_not_lead_to_a_device() {
    let dir = Scratch::new("device");
    dir.directories(&["out"]);
    dir.write("name", b"first\n");
    symlink("/dev/null", dir.0.join("out/name.zst")).unwrap();
    let args = ["-f", "--rm", "--output-dir-flat", "out", "name"];
    assert!(dir.zstd(&args).status.success());
    assert_eq!(dir.zstd(&["-dc", "out/name.zst"]).stdout, b"first\n");
}

#[test]
fn a_number_apart_from_its_option_is_refused() {
    let dir = Scratch::new("apart");
    dir.write("2", b"first\n");
    dir.write("data", b"second\n");
    for option in ["-T", "-B", "-M", "-qT"] {
        let out = dir.zstd(&["--rm", option, "2", "data"]);
        assert_eq!(out.status.code(), Some(1), "{option}");
        assert!(dir.exists("2") && dir.exists("data"), "{option}");
        assert!(!dir.exists("2.zst") && !dir.exists("data.zst"), "{option}");
    }
    assert!(dir
        .zstd(&["-q", "-T2", "-B1M", "-M8M", "data"])
        .status
        .success());
}

#[test]
fn help_and_version_name_the_command() {
    let dir = Scratch::new("about");
    let text = |args: &[&str]| {
        let out = dir.zstd(args);
        assert!(out.status.success() && out.stderr.is_empty());
        String::from_utf8(out.stdout).unwrap()
    };
    for option in ["-h", "-H", "--help"] {
        assert_eq!(text(&[option]), include_str!("help.txt"));
    }
    let version = env!("CARGO_PKG_VERSION");
    for option in ["-V", "--version"] {
        assert_eq!(text(&[option]), format!("zstd (Wonderland) {version}\n"));
    }
    // Scripts read the number alone.
    assert_eq!(text(&["-q", "-V"]), format!("{version}\n"));
}
