//! pwconv(8) accepts public password fields and incomplete pairs. The normal
//! editor deliberately refuses both. Keep these rules local to conversion.
use super::*;
use ac::journal::{no_hook, open, reclaim};
use std::collections::{BTreeMap, BTreeSet};

fn parse_table(data: &[u8], count: usize) -> Result<Table> {
    let mut seen = BTreeSet::new();
    let mut rows = Vec::new();
    for line in data.split_inclusive(|b| *b == b'\n') {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        let row: Row = line
            .split(|b| *b == b':')
            .take(count + 1)
            .map(<[u8]>::to_vec)
            .collect();
        if row.len() != count
            || line.iter().any(u8::is_ascii_control)
            || row[0].is_empty()
            || !seen.insert(row[0].clone())
        {
            return Err("invalid or duplicate account record".into());
        }
        rows.push(row)
    }
    Ok(rows)
}
fn serialize(rows: &Table) -> Result<Vec<u8>> {
    let mut bytes = vec![];
    for row in rows {
        if row
            .iter()
            .any(|f| f.contains(&b':') || f.iter().any(u8::is_ascii_control))
        {
            return Err("invalid field".into());
        }
        bytes.extend(row.join(&b':'));
        bytes.push(b'\n');
        if bytes.len() > 1 << 20 {
            return Err("database exceeds 1 MiB".into());
        }
    }
    Ok(bytes)
}

fn convert(root: &Path, group: bool, undo: bool) -> Result<()> {
    let (normal, private) = if group {
        ("group", "gshadow")
    } else {
        ("passwd", "shadow")
    };
    let source = read(root, normal, 0o644)?.ok_or("missing public database")?;
    let saved = read(root, private, 0o600)?;
    if undo && saved.is_none() {
        return Ok(());
    }
    let mut public = parse_table(&source, if group { 4 } else { 7 })?;
    let mut hidden = parse_table(
        saved.as_deref().unwrap_or_default(),
        if group { 4 } else { 9 },
    )?;
    let names: BTreeSet<_> = public.iter().map(|r| r[0].clone()).collect();
    hidden.retain(|r| names.contains(&r[0]));
    let existing: BTreeMap<_, _> = hidden
        .iter()
        .enumerate()
        .map(|(i, r)| (r[0].clone(), i))
        .collect();
    let defaults = if group || undo {
        edit::Defaults::default()
    } else {
        edit::Defaults::load(root)?
    };
    // pwconv rejects elevated invocations. A non-root writer can only
    // specify the day for a database that they own in an offline tree.
    let day = source_day().to_string().into_bytes();
    for row in &mut public {
        number(&row[2])?;
        if !group {
            number(&row[3])?;
        }
        if undo {
            if let Some(i) = existing.get(&row[0]) {
                row[1] = hidden[*i][1].clone();
            }
            continue;
        }
        if let Some(i) = existing.get(&row[0]) {
            if row[1] != b"x" {
                hidden[*i][1] = row[1].clone();
                if !group {
                    hidden[*i][2] = day.clone();
                }
            }
            if group {
                hidden[*i][3] = row[3].clone()
            }
        } else if group {
            hidden.push(vec![row[0].clone(), row[1].clone(), vec![], row[3].clone()])
        } else {
            let mut entry = batch::aging(&defaults, false, &row[0], &row[1]);
            entry[2] = day.clone();
            hidden.push(entry)
        }
        row[1] = b"x".to_vec();
    }
    // Make the receiving copy durable before removing any original value.
    // A crash between the two writes leaves a repeatable conversion.
    let bytes = serialize(&public)?;
    if !undo {
        ac::replace(root, private, &serialize(&hidden)?, 0o600, &mut || Ok(()))?;
    }
    if bytes != source {
        ac::replace(root, normal, &bytes, 0o644, &mut || Ok(()))?;
    }
    if undo {
        fs::remove_file(root.join("etc").join(private)).map_err(ioerr)?;
        fs::File::open(root.join("etc"))
            .and_then(|f| f.sync_all())
            .map_err(ioerr)?;
    }
    Ok(())
}

pub(super) fn run(root: &Path, tool: &str, live: bool) -> Result<()> {
    if live && tool == "pwunconv" {
        return Err("login requires shadow, use -R with an offline tree".into());
    }
    let previous = deferred()?;
    let result = cleanup::journaled(root, || {
        let _lock = ac::Lock::acquire_prefix(root)?;
        let result = open(root, &mut no_hook)
            .and_then(|_| convert(root, tool.starts_with("grp"), tool.contains("unconv")));
        result.and(reclaim(root, &mut no_hook))
    });
    previous.restore().map_err(ioerr)?;
    result
}
