use super::*;
use std::{os::unix::fs::OpenOptionsExt, process::Command};

pub(super) fn edit(root: &Path, tool: &str, a: &Args, old: &Db, dir: &Path) -> Result<()> {
    if !a.0.operands.is_empty() || a.has("passwd") && a.has("group") {
        return Err("incompatible options".into());
    }
    let group = a.has("group") || tool == "vigr" && !a.has("passwd");
    let file = match (group, a.has("shadow")) {
        (true, true) => "gshadow",
        (true, false) => "group",
        (false, true) => "shadow",
        (false, false) => "passwd",
    };
    let mut db = old.clone();
    let table = match file {
        "passwd" => &mut db.users,
        "shadow" => &mut db.passwords,
        "group" => &mut db.groups,
        _ => groups::protected(&mut db),
    };
    let original = encode(table, file)?;
    let bytes = edit_copy(root, file, dir, &original)?;
    if bytes == original {
        if !a.has("quiet") {
            eprintln!("{tool}: no changes")
        }
        return Ok(());
    }
    let replacement = decode(&bytes, file)?;
    // Refuse truncation even when the cut lands on a record boundary.
    if !bytes.ends_with(b"\n")
        || replacement.is_empty()
        || table.iter().any(|r| index(&replacement, &r[0]).is_none())
    {
        return Err("incomplete account file".into());
    }
    *table = replacement;
    if group {
        if let Some(secrets) = &mut db.secrets {
            for g in &mut db.groups {
                let j = lookup(secrets, &g[0])?;
                if file == "group" {
                    secrets[j][3] = g[3].clone()
                } else {
                    g[3] = secrets[j][3].clone()
                }
            }
        }
    }
    db.validate()?;
    publish(root, old, &db)
}

fn edit_copy(root: &Path, file: &str, dir: &Path, bytes: &[u8]) -> Result<Vec<u8>> {
    let target = dir.join(file);
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&target)
        .map_err(ioerr)?;
    f.write_all(bytes)
        .and_then(|_| f.sync_all())
        .map_err(ioerr)?;
    drop(f);
    let editor = ["VISUAL", "EDITOR"]
        .iter()
        .find_map(|key| std::env::var_os(key).filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "/bin/vi".into());
    // Let a cancelled editing session terminate normally. The separate
    // cleanup process retains its mask and handles abandoned files.
    let blocked = bu_sys::SignalSet::current().map_err(ioerr)?;
    let mut cmd = Command::new(editor);
    cmd.arg(file)
        .current_dir(dir)
        .env("TMPDIR", fs::canonicalize(dir).map_err(ioerr)?);
    bu_sys::SignalSet::default().restore().map_err(ioerr)?;
    let status = cmd.status();
    blocked.restore().map_err(ioerr)?;
    if !status.map_err(ioerr)?.success() {
        return Err("editor failed".into());
    }
    read(
        root,
        &format!(".account-edit-{}/{file}", std::process::id()),
        0o600,
    )?
    .ok_or_else(|| "missing edited file".into())
}
