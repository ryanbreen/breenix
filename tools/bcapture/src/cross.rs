//! Linux helpers are built from the same locked workspace as the guest.
use super::{container, Case, Oracle, Result, Suite};

#[test]
fn installed_capture_builds_the_suite_worktree() {
    let checkout = tempfile::tempdir().unwrap();
    let workspace = checkout.path().join("userland");
    let suite = workspace.join("gzip/suite");
    std::fs::create_dir_all(&suite).unwrap();
    std::fs::write(workspace.join("Cargo.toml"), "[workspace]").unwrap();
    assert_eq!(
        workspace_for(&suite).unwrap(),
        workspace.canonicalize().unwrap()
    );
}

fn workspace_for(suite: &Path) -> std::io::Result<PathBuf> {
    // A cargo-installed bcapture may outlive its original checkout.
    // For a temporary manifest copy, use the caller's working tree.
    let dir = suite.canonicalize()?;
    let cwd = std::env::current_dir()?;
    dir.ancestors()
        .chain(cwd.ancestors())
        .map(|root| root.join("userland"))
        .find(|path| path.join("Cargo.toml").is_file())
        .ok_or_else(|| std::io::Error::other("cannot locate userland workspace for capture"))
}
use std::{
    fs::File,
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub struct Support {
    pub tree: Option<(PathBuf, PathBuf)>,
    pub encoder: Option<PathBuf>,
    decoder: Option<Oracle>,
    target: String,
}

fn build(
    workspace: &Path,
    target: &str,
    package: &str,
    kind: &str,
    binary: &str,
) -> Result<PathBuf> {
    let dest = workspace.join("target");
    let status = Command::new("cargo")
        .current_dir(workspace)
        .env(
            format!(
                "CARGO_TARGET_{}_LINKER",
                target.replace('-', "_").to_uppercase()
            ),
            "rust-lld",
        )
        .args([
            "build",
            "--locked",
            "--offline",
            "-j",
            "8",
            "--release",
            "--target",
            target,
            "--target-dir",
        ])
        .arg(&dest)
        .args(["-p", package, kind, binary])
        .status()?;
    if !status.success() {
        return Err(format!("cannot build {binary} for {target}").into());
    }
    let mut path = dest.join(target).join("release");
    if kind == "--example" {
        path.push("examples");
    }
    Ok(path.join(binary))
}

impl Support {
    pub fn new(
        dir: &Path,
        suite: &Suite,
        oracle: &Oracle,
        decoder: Option<&str>,
    ) -> Result<Option<Self>> {
        let tree = suite
            .cases
            .iter()
            .any(|c| c.source == "gnu" && !c.tree.is_empty());
        let cross = suite.cases.iter().any(|c| {
            c.cross_decode
                || archive_member(c, &suite.binary)
                || compressed_member(c, &suite.binary)
        });
        if cross != decoder.is_some() {
            return Err("cross_decode cases require --linux --cross-decode DECODER".into());
        }
        if !tree && !cross {
            return Ok(None);
        }
        if !matches!(oracle, Oracle::Linux { .. }) {
            return Err("tree and cross-decode captures require --linux".into());
        }
        let arch = Command::new("docker")
            .args([
                "image",
                "inspect",
                "--format",
                "{{.Architecture}}",
                oracle.image(),
            ])
            .output()?;
        if !arch.status.success() {
            return Err("cannot identify image architecture".into());
        }
        let target = match arch.stdout.trim_ascii() {
            b"arm64" => "aarch64-unknown-linux-musl",
            b"amd64" => "x86_64-unknown-linux-musl",
            _ => return Err("unsupported image architecture".into()),
        };
        let workspace = workspace_for(dir)?;
        let tree = if tree {
            Some((
                build(&workspace, target, "bu-case", "--example", "bcapture-tree")?,
                dir.join("manifest.json").canonicalize()?,
            ))
        } else {
            None
        };
        let (decoder, encoder) = if let Some(name) = decoder {
            let supported = match suite.binary.as_str() {
                "tar" | "cpio" => name == suite.binary,
                "zip" => name == "unzip",
                "zstd" => name == "zstd",
                _ => matches!(
                    name,
                    "gzip" | "bzip2" | "xz" | "lzma" | "lzop" | "base64" | "uudecode"
                ),
            };
            if !supported {
                return Err("unsupported reference decoder".into());
            }
            let decoder = Oracle::linux(name)?;
            if oracle.image() != decoder.image() {
                return Err("Linux image changed during capture".into());
            }
            (
                Some(decoder),
                Some(build(
                    &workspace,
                    target,
                    &suite.program,
                    "--bin",
                    &suite.binary,
                )?),
            )
        } else {
            (None, None)
        };
        Ok(Some(Self {
            tree,
            decoder,
            encoder,
            target: target.into(),
        }))
    }

    pub fn verify(&self, dir: &Path, case: &Case, data: &[u8], name: &str) -> Result<String> {
        let decoder = self.decoder.as_ref().ok_or("missing decoder")?;
        // unzip seeks to the central directory. Only expose the encoded
        // archive, read-only, to its isolated decoder.
        let archive = if name == "zip" {
            let mut file = tempfile::NamedTempFile::new()?;
            file.write_all(data)?;
            Some(file)
        } else {
            None
        };
        let mut encoded = tempfile::tempfile()?;
        encoded.write_all(data)?;
        let mut decode = |flags: &[&str], output: Stdio| -> Result<_> {
            encoded.rewind()?;
            let mut cmd = container(false);
            if let Some(file) = &archive {
                cmd.arg("-v")
                    .arg(format!("{}:/archive.zip:ro", file.path().display()));
            }
            Ok(cmd
                .args([decoder.image(), "/usr/bin/timeout", "-s", "KILL"])
                .arg(format!("{}s", case.timeout.as_secs_f64()))
                .arg(decoder.path())
                .args(flags)
                .stdin(encoded.try_clone()?)
                .stdout(output)
                .spawn()?)
        };
        let flags: &[&str] = match decoder.name() {
            "tar" if compressed_member(case, name) => {
                // GNU tar §8.1.1 requires an explicit decoder on a pipe.
                let flag = case
                    .argv
                    .iter()
                    .filter_map(|s| s.to_str())
                    .find(|s| matches!(*s, "-z" | "-j" | "-J" | "--lzma"))
                    .ok_or("compressed-member needs an explicit compression flag")?;
                &[flag, "-xOf", "-", "member"]
            }
            "tar" => &["-xOf", "-", "member"],
            "cpio" => &["-i", "--to-stdout", "--quiet", "member"],
            "unzip" => &["-p", "/archive.zip"],
            "base64" => &["-d"],
            "uudecode" => &["-o", "-"],
            _ => &["-dc"],
        };
        if flags == ["-dc"] && !decode(&["-t"], Stdio::null())?.wait()?.success() {
            return Err("reference integrity check failed".into());
        }
        let mut input = if archive_member(case, name) || compressed_member(case, name) {
            let root = tempfile::tempdir()?;
            let fixture = case.fixture.as_deref().ok_or("missing member fixture")?;
            let spec =
                std::fs::read_to_string(dir.join("fixtures").join(format!("{fixture}.json")))?;
            bu_case::Fixture::parse(&spec)?.materialize(root.path())?;
            let path = root.path().join("member");
            if !path.symlink_metadata()?.is_file() {
                return Err("expected regular file member".into());
            }
            File::open(path)?
        } else {
            File::open(dir.join("inputs").join(format!("{}.in", case.id)))?
        };
        let mut child = decode(flags, Stdio::piped())?;
        let mut output = child.stdout.take().unwrap();
        // Compare in bounded chunks, including the final EOF on both sides.
        let equal = (|| -> std::io::Result<bool> {
            let mut want = [0; 16384];
            let mut got = [0; 16384];
            loop {
                let n = output.read(&mut got)?;
                if n == 0 {
                    return Ok(input.read(&mut want)? == 0);
                }
                input.read_exact(&mut want[..n])?;
                if want[..n] != got[..n] {
                    return Ok(false);
                }
            }
        })();
        drop(output);
        if !child.wait()?.success() || !equal? {
            return Err("reference decoder did not reproduce the input".into());
        }
        Ok(format!(
            "Breenix {name} {}\tdecoded by {}",
            self.target,
            decoder.version()?
        ))
    }
}

pub fn archive_member(case: &Case, binary: &str) -> bool {
    matches!(binary, "tar" | "cpio") && case.fixture.as_deref() == Some("archive-member")
}

pub fn compressed_member(case: &Case, binary: &str) -> bool {
    matches!(binary, "tar" | "lzop") && case.fixture.as_deref() == Some("compressed-member")
}
