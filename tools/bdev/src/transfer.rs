//! The box's side of a source sync: one command lists the mirror, one removes, and one tar
//! stream brings every file that differs.

use super::{checked, BoxPaths};
use bsync::tree::{Entry, Tree};
use bsync::Result;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Every entry below `roots`, which the listing creates if they are missing. Paths start
/// with their root. What `excludes` names is listed as `Other`, and is not opened.
pub(super) fn inventory(
    remote: &BoxPaths<'_>,
    roots: &[&str],
    excludes: &[String],
) -> Result<Tree> {
    // A mirror's roots come from sync.json and Cargo: no root starts with a dash or has a space.
    let roots = roots.join(" ");
    let excluded = excludes
        .iter()
        .map(|glob| match glob.strip_prefix("**/") {
            Some(path) => format!("-path '*/{path}'"),
            None => format!("-name '{glob}'"),
        })
        .collect::<Vec<_>>()
        .join(" -o ");
    let script = format!(
        "cd \"$1\" && /bin/mkdir -p {roots} && \
         /bin/find {roots} \\( {excluded} \\) -printf 'o\\t0\\t0\\t%p\\0' -prune \
         -o -printf '%y\\t%m\\t%s\\t%p\\0' && printf '\\0' && \
         /bin/find {roots} \\( {excluded} \\) -prune -o -type f -print0 | /bin/xargs -0 -r /bin/sha256sum -z"
    );
    parse_inventory(&remote.run(&["/bin/sh", "-c", &script, "sh", remote.source])?)
}

fn parse_inventory(bytes: &[u8]) -> Result<Tree> {
    let text = std::str::from_utf8(bytes)?;
    let (entries, digests) = text
        .split_once("\0\0")
        .ok_or("the box's source listing is incomplete")?;
    let mut tree = Tree::new();
    for line in entries.split('\0') {
        let mut fields = line.splitn(4, '\t');
        let mut field = || {
            fields
                .next()
                .ok_or(format!("invalid source listing: {line:?}"))
        };
        let (kind, mode, size, path) = (field()?, field()?, field()?, field()?);
        let mode = u32::from_str_radix(mode, 8)?;
        let entry = match kind {
            "d" => Entry::Dir(mode),
            "f" => Entry::File {
                size: size.parse()?,
                mode,
                digest: String::new(),
            },
            _ => Entry::Other,
        };
        tree.insert(path.into(), entry);
    }
    for line in digests.split_terminator('\0') {
        let (sum, path) = line.split_once("  ").ok_or("invalid source digest")?;
        if let Some(Entry::File { digest, .. }) = tree.get_mut(path) {
            *digest = sum.into();
        }
    }
    Ok(tree)
}

/// Remove these files and empty directories, in this order.
pub(super) fn remove(remote: &BoxPaths<'_>, paths: &[String]) -> Result<()> {
    let script = "cd \"$1\" && exec /bin/xargs -0 /bin/rm -fd --";
    pipe(
        list(paths)?,
        remote.ssh(&["/bin/sh", "-c", script, "sh", remote.source]),
        "remove old sources",
    )
}

/// Send these files and directories of `snapshot` as one compressed tar stream. Cargo rebuilds
/// what is newer than its last build, so each gets the box's current time.
pub(super) fn send(remote: &BoxPaths<'_>, snapshot: &Path, paths: &[String]) -> Result<()> {
    let mut archive = Command::new("/usr/bin/tar")
        .args(["-czf", "-", "--no-xattrs", "--no-mac-metadata"])
        .args(["--no-recursion", "--null", "-T", "-", "-C"])
        .arg(snapshot)
        .stdin(list(paths)?)
        .stdout(Stdio::piped())
        .spawn()?;
    let stream = archive.stdout.take().expect("piped");
    let sent = pipe(
        stream,
        remote.ssh(&[
            "/bin/tar",
            "-xzpmf",
            "-",
            "--no-same-owner",
            "-C",
            remote.source,
        ]),
        "send the sources",
    );
    let packed = archive.wait()?;
    // The box's own error says more than the broken pipe it leaves here.
    sent?;
    if !packed.success() {
        return Err(format!("tar failed ({packed})").into());
    }
    Ok(())
}

fn list(paths: &[String]) -> Result<std::fs::File> {
    use std::io::Seek;
    let mut file = tempfile::tempfile()?;
    for path in paths {
        file.write_all(path.as_bytes())?;
        file.write_all(b"\0")?;
    }
    file.rewind()?;
    Ok(file)
}

fn pipe(input: impl Into<Stdio>, mut command: Command, step: &str) -> Result<()> {
    checked(command.stdin(input).output()?, step).map(drop)
}

#[test]
fn a_listing_joins_each_file_with_its_digest() {
    let tree = parse_inventory(
        b"d\t755\t4096\tlibs/a\0f\t644\t3\tlibs/a/lib.rs\0l\t777\t1\tlibs/a/link\0\0abc  libs/a/lib.rs\0",
    )
    .unwrap();
    assert_eq!(
        tree.into_iter().collect::<Vec<_>>(),
        [
            ("libs/a".into(), Entry::Dir(0o755)),
            (
                "libs/a/lib.rs".into(),
                Entry::File {
                    size: 3,
                    mode: 0o644,
                    digest: "abc".into()
                }
            ),
            ("libs/a/link".into(), Entry::Other),
        ]
    );
    assert!(parse_inventory(b"d\t755\t4096\tlibs/a\0").is_err());
}
