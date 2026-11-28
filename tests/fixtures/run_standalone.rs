use std::{fs, path::Path, process::Command};

pub fn run(relative: &str, cases: &[&[&str]], with_libbreenix: bool) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let scratch = std::env::temp_dir().join(format!("metal-host-check-{}", std::process::id()));
    fs::create_dir(&scratch).unwrap();
    struct Scratch<'a>(&'a Path);
    impl Drop for Scratch<'_> {
        fn drop(&mut self) {
            fs::remove_dir_all(self.0).unwrap();
        }
    }
    let _cleanup = Scratch(&scratch);
    let (binary, build) = if with_libbreenix {
        let manifest = scratch.join("Cargo.toml");
        fs::write(&manifest, format!(r#"
[package]
name = "fixture"
version = "0.0.0"
edition = "2021"
[[bin]]
name = "fixture"
path = {:?}
[dependencies]
libbreenix = {{ path = {:?}, features = ["std"] }}
[workspace]
"#, root.join(relative), root.join("libs/libbreenix"))).unwrap();
        let target = scratch.join("build");
        let build = Command::new("cargo").args(["build", "--offline", "--manifest-path"])
            .arg(&manifest).arg("--target-dir").arg(&target).output().unwrap();
        (target.join("debug/fixture"), build)
    } else {
        let binary = scratch.join("fixture");
        let build = Command::new("rustc").args(["--edition=2021", "-Dwarnings"])
            .arg(root.join(relative)).arg("-o").arg(&binary).output().unwrap();
        (binary, build)
    };
    assert!(build.status.success(), "{}", String::from_utf8_lossy(&build.stderr));
    for (number, args) in cases.iter().enumerate() {
        let directory = scratch.join(number.to_string());
        fs::create_dir(&directory).unwrap();
        let result = Command::new(&binary).arg(&directory).args(*args).output().unwrap();
        assert!(result.status.success(), "{}{}", String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr));
    }
}
