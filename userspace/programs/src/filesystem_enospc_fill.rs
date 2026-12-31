//! Fill and observe the file without architecture-specific guest interfaces.
use std::io::Write;

/// The size of a page, and of a node of BreenFS.
const PAGE: usize = 4096;
const NODE: usize = 4 * PAGE;

/// Whether a write of `chunk` bytes at `at` may take `n` (docs/fs/breenfs-design.md, 2.8):
/// all of them, or of several pages the part that fits, which ends where a node could begin.
pub fn may_take(at: usize, chunk: usize, n: usize) -> bool {
    n == chunk || chunk > PAGE && n > 0 && n < chunk && (at + n) % NODE == 0
}

pub fn fill_and_observe(
    file: &mut impl Write,
    chunk: &[u8],
    mut observe: impl FnMut(usize) -> Result<(), String>,
) -> Result<usize, String> {
    let mut accepted = 0;
    loop {
        match file.write(chunk) {
            Ok(n) if may_take(accepted, chunk.len(), n) => accepted += n,
            Err(error) if error.raw_os_error() == Some(28) => {
                observe(accepted)?;
                return Ok(accepted);
            },
            result => return Err(format!("fill write returned {result:?}")),
        }
    }
}
