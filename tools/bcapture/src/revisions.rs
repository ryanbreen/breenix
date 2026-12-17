//! Amortize container startup for the fixed, read-only history comparison.
use super::*;
use std::io::{BufRead, Cursor};

pub(super) fn capture(dir: &Path, cases: &[&Case]) -> Result<Vec<Goldens>> {
    let tmp = tempdir()?;
    let root = scratch_tree(tmp.path())?;
    fs::write(root.join("capture.sh"), include_bytes!("revisions.sh"))?;
    for (i, case) in cases.iter().enumerate() {
        if case
            .argv
            .iter()
            .map(|s| s.to_str().unwrap_or_default())
            .ne(["-u", "-L", "a", "-L", "b", "a", "b"])
            || !case.env.is_empty()
            || case.timeout.as_secs_f64() != 5.0
            || !matches!(case.stdout, Stdout::Capture)
            || fs::metadata(dir.join("inputs").join(format!("{}.in", case.id)))?.len() != 0
        {
            return Err("unexpected history case".into());
        }
        let path = dir.join("fixtures").join(format!(
            "{}.json",
            case.fixture.as_ref().ok_or("missing fixture")?
        ));
        let pair = root.join(format!("pair-{i:08}"));
        fs::create_dir(&pair)?;
        Fixture::parse(&fs::read_to_string(path)?)?.materialize(&pair)?;
        for name in ["a", "b"] {
            if !pair.join(name).symlink_metadata()?.is_file() {
                return Err("expected two files".into());
            }
        }
    }
    let output = Oracle::Debian("/bin/sh".into())
        .command(&root, None, None)?
        .arg("/fixture/capture.sh")
        .output()?;
    if !output.status.success() || !output.stderr.is_empty() {
        return Err(format!(
            "history capture failed: {} {:?}",
            output.status, output.stderr
        )
        .into());
    }
    let mut data = Cursor::new(output.stdout);
    let mut results = Vec::new();
    for _ in cases {
        let mut line = String::new();
        data.read_line(&mut line)?;
        let (status, len) = line.trim_end().split_once(' ').ok_or("missing frame")?;
        let len: usize = len.trim().parse()?;
        if !matches!(status, "0" | "1") || len > MAX_OUTPUT {
            return Err("invalid frame".into());
        }
        let mut out = vec![0; len];
        data.read_exact(&mut out)?;
        results.push(Goldens {
            tree: None,
            out,
            err: vec![],
            status: status.into(),
        });
    }
    if !data.fill_buf()?.is_empty() {
        return Err("unexpected extra frame".into());
    }
    Ok(results)
}
