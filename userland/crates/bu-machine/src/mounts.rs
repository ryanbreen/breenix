use bu_sys::Mount;
use std::{io, path::Path};

/// Read the selected process's mount file.
pub fn mounts_at(path: &Path) -> io::Result<Vec<Mount>> {
    Mount::parse(&std::fs::read(path)?)
}
