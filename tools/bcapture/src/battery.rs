//! `bcapture --linux --battery DIR`: record a Wonderland integration battery
//! (userland/batteries/NAME) against the pinned Linux reference image.
//!
//! The battery runner and the fixture server come from the directory named by
//! `BCAPTURE_BATTERY_BIN`, built statically for Linux. The runner executes
//! every step twice in the isolated container, as an unprivileged user, with
//! the image's own commands first on PATH and `/bin/sh` as the step shell. It
//! refuses to write records unless both runs agree. bcapture then writes
//! `golden/records`, `golden/final.out`, and `golden/ORACLE`, which names the
//! image ID and each header command's resolved path and package version.
use crate::{container, linux_image, Result};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::{tempdir_in, NamedTempFile};

/// The names in a battery's `# commands:` ... `# end` block.
pub(crate) fn header_commands(script: &str) -> Result<Vec<String>> {
    let mut lines = script.lines().skip_while(|l| *l != "# commands:");
    if lines.next().is_none() {
        return Err("battery.sh has no '# commands:' block".into());
    }
    let mut names = Vec::new();
    for line in lines {
        if line == "# end" {
            return Ok(names);
        }
        let name = line
            .strip_prefix("#   ")
            .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_graphic() && b != b'/'))
            .ok_or_else(|| format!("unexpected header line {line:?}"))?;
        names.push(name.to_owned());
    }
    Err("battery.sh header has no '# end'".into())
}

/// One `PATH\tPACKAGE VERSION` line per name, resolved inside the image.
fn resolve(image: &str, names: &[String]) -> Result<Vec<(String, String)>> {
    let output = container(false)
        .args([
            image,
            "/bin/sh",
            "-c",
            "script=$1; shift; for name; do /bin/sh -c \"$script\" bcapture \"$name\" \
             || { echo \"cannot identify $name\" >&2; exit 1; }; done",
            "bcapture",
            include_str!("linux.sh"),
        ])
        .args(names)
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned().into());
    }
    let rows: Vec<(String, String)> = std::str::from_utf8(&output.stdout)?
        .lines()
        .map(|l| l.split_once('\t').map(|(p, v)| (p.to_owned(), v.to_owned())))
        .collect::<Option<_>>()
        .ok_or("malformed package line")?;
    if rows.len() != names.len() {
        return Err("missing package lines".into());
    }
    Ok(rows)
}

fn absolute(var: &str) -> Result<PathBuf> {
    let dir = PathBuf::from(std::env::var_os(var).ok_or(format!("set {var}"))?);
    if !dir.is_absolute() {
        return Err(format!("{var} must be an absolute path").into());
    }
    Ok(dir)
}

pub(crate) fn capture(dir: &Path) -> Result<()> {
    let dir = dir.canonicalize()?;
    let script = fs::read_to_string(dir.join("battery.sh"))?;
    let mut names = vec!["sh".to_owned()];
    names.extend(header_commands(&script)?);
    let bin = absolute("BCAPTURE_BATTERY_BIN")?;
    for tool in ["battery", "fixtured"] {
        if !bin.join(tool).is_file() {
            return Err(format!("BCAPTURE_BATTERY_BIN has no {tool}").into());
        }
    }
    let image = linux_image()?;
    let rows = resolve(&image, &names)?;
    let golden = dir.join("golden");
    if !golden.exists() {
        fs::create_dir(&golden)?;
    }
    // The container's user writes the records into a fresh directory.
    let out = tempdir_in(&golden)?;
    fs::set_permissions(out.path(), fs::Permissions::from_mode(0o777))?;
    let mount = |from: &Path, to: &str, mode: &str| {
        format!("type=bind,source={},target={to}{mode}", from.display())
    };
    let status = Command::new("docker")
        .args([
            "run",
            "--rm",
            "--network=none",
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--pids-limit=64",
            "--user=1000:1000",
            "--tmpfs=/tmp:exec,mode=1777",
        ])
        .arg("--mount")
        .arg(mount(&dir, "/battery", ",readonly"))
        .arg("--mount")
        .arg(mount(&bin, "/opt/battery", ",readonly"))
        .arg("--mount")
        .arg(mount(out.path(), "/out", ""))
        .args([
            image.as_str(),
            "/opt/battery/battery",
            "--path=/usr/bin:/bin",
            "--sh=/bin/sh",
            "--fixtured=/opt/battery/fixtured",
            "--runs=2",
            "--record=/out",
            "/battery",
            "/tmp/work",
        ])
        .stdin(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(format!("the battery runner failed: {status}").into());
    }
    let mut oracle = String::new();
    for (name, (path, version)) in names.iter().zip(&rows) {
        oracle.push_str(&format!("{name}\t{image} {path}\t{version}\n"));
    }
    let mut staged = Vec::new();
    for name in ["records", "final.out"] {
        let mut file = NamedTempFile::new_in(&golden)?;
        std::io::copy(&mut fs::File::open(out.path().join(name))?, &mut file)?;
        staged.push((file, name));
    }
    let mut file = NamedTempFile::new_in(&golden)?;
    std::io::Write::write_all(&mut file, oracle.as_bytes())?;
    staged.push((file, "ORACLE"));
    for (file, name) in staged {
        file.persist(golden.join(name))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_names_come_from_the_block() {
        let script = "#!/bin/sh\n# battery: x.\n# commands:\n#   cat\n#   sort\n# end\ncat a | sort\n";
        assert_eq!(header_commands(script).unwrap(), ["cat", "sort"]);
        assert!(header_commands("# commands:\n#   a b\n# end\n").is_err());
        assert!(header_commands("# commands:\n#   ../x\n# end\n").is_err());
        assert!(header_commands("# commands:\n#   cat\n").is_err());
        assert!(header_commands("cat\n").is_err());
    }
}
