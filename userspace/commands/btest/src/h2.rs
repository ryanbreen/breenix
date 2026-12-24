//! Live procfs and allocation checks for dynamic fields outside the tree digest.
use std::{fs, io, os::unix::fs::MetadataExt, path::Path};

pub(super) fn allocation(id: &str, dir: &Path) -> Result<(), String> {
    let sectors = match id {
        "allocate" => 8,
        "dig" | "mixed" | "punch" => 16,
        "keep" => 32,
        "zero" => 24,
        _ => return Ok(()),
    };
    let path = if id == "allocate" {
        use std::os::unix::ffi::OsStrExt;
        dir.join(std::ffi::OsStr::from_bytes(b"f\xff"))
    } else {
        dir.join("data")
    };
    let actual = fs::metadata(&path).map_err(|e| e.to_string())?.blocks();
    if actual != sectors {
        return Err(format!("expected {sectors} sectors, found {actual}"));
    }
    #[cfg(target_os = "breenix")]
    if matches!(id, "dig" | "mixed") {
        use libbreenix::{
            fs::{lseek, SEEK_HOLE},
            Fd,
        };
        use std::os::fd::AsRawFd;
        let file = fs::File::open(path).map_err(|e| e.to_string())?;
        let hole = lseek(Fd::from_raw(file.as_raw_fd() as u64), 0, SEEK_HOLE)
            .map_err(|e| e.to_string())?;
        if hole != 4096 {
            return Err(format!("expected hole at 4096, found {hole}"));
        }
    }
    Ok(())
}

// Object counts can change while the child runs. Names and geometry must
// agree with every cache in the kernel snapshot, in name order.
pub(super) fn slab_rows(out: &[u8]) -> io::Result<Vec<u8>> {
    use io::Read;
    let mut data = String::new();
    fs::File::open("/proc/slabinfo")?
        .take(1 << 20)
        .read_to_string(&mut data)?;
    let mut rows = Vec::new();
    for line in data.lines().skip(2) {
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        if fields.len() < 16 {
            return Err(io::Error::other("short slabinfo record"));
        }
        rows.push((fields[0], fields[4]));
    }
    rows.sort_unstable();
    let text = std::str::from_utf8(out).map_err(io::Error::other)?;
    let (summary, table) = text
        .split_once("\n\n")
        .ok_or_else(|| io::Error::other("missing slab table"))?;
    if !summary.contains("Active / Total Objects") || rows.is_empty() {
        return Err(io::Error::other("missing slab summary or kernel records"));
    }
    let mut lines = table.lines();
    let header = lines.next().unwrap_or_default().trim_end();
    for (name, per) in rows {
        let fields: Vec<_> = lines
            .next()
            .unwrap_or_default()
            .split_ascii_whitespace()
            .collect();
        if fields.len() != 8 || fields[7] != name || fields[5] != per {
            return Err(io::Error::other(format!(
                "expected {name} with {per} objects per slab, got {fields:?}"
            )));
        }
    }
    if lines.next().is_some() {
        return Err(io::Error::other("extra slab rows"));
    }
    Ok(format!("{header}\n").into_bytes())
}
