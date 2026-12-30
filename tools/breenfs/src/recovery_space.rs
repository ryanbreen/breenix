//! RS1 and RS2 (DEV-225(4a), DEV-246(4)): a full check also asks the writer's bounded
//! recovery service whether a cut with one ROOT can be opened writable. This
//! pass, unlike the format checks, deliberately runs the writer's evaluator:
//! the finding is that evaluator's verdict on the selected generation.

use std::fs::File;
use std::io::{Seek, SeekFrom};
use std::os::unix::fs::FileExt;
use std::path::Path;

use breenfs::block::{BlockDevice, BlockError};
use breenfs::commit::DeviceStore;
use breenfs::format::BLOCK_SIZE;
use breenfs::ops::Files;
use breenfs::{recover, recovery_service as service};

/// A read-only image. Writes are refused, so the check cannot repair a slot.
pub(crate) struct Image(File, u64);

impl Image {
    pub(crate) fn open(path: &Path) -> std::io::Result<Self> {
        let mut file = File::open(path)?;
        let blocks = file.seek(SeekFrom::End(0))? / BLOCK_SIZE as u64;
        Ok(Self(file, blocks))
    }
}

impl BlockDevice for Image {
    fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        let len = buf.len().min(BLOCK_SIZE);
        self.0
            .read_exact_at(&mut buf[..len], block * BLOCK_SIZE as u64)
            .map_err(|_| BlockError::IoError)
    }
    fn write_block(&self, _: u64, _: &[u8]) -> Result<(), BlockError> {
        Err(BlockError::IoError)
    }
    fn block_size(&self) -> usize {
        BLOCK_SIZE
    }
    fn num_blocks(&self) -> u64 {
        self.1
    }
    fn flush(&self) -> Result<(), BlockError> {
        Err(BlockError::IoError)
    }
}

/// The writable recovery finding for the selected single-root cut.
/// `format_error`: a format check has already reported an error. Then an
/// evaluator that could not decode or verify a tree node
/// (`restates_format_error`) restates that error and adds no RS2; a refusal
/// for another reason, such as invalid FREE stock or the evaluator's work
/// limit, still reports RS2 beside the format finding.
pub fn finding(path: &Path, format_error: bool) -> Option<(&'static str, String)> {
    let image = Image::open(path).ok()?;
    let selected = recover::recover(&image, false).ok()?;
    let root = service::single_root(&image, &selected).ok()??;
    let error = match service::evaluate(&image, &selected, &service::single_root_price) {
        Ok(_) => return None,
        Err(error @ service::Error::RecoverySpace) => error,
        Err(error) if format_error && restates_format_error(&error) => return None,
        Err(error) => return Some(("RS2", format!(
            "recovery-evaluate generation {}: cannot certify writable recovery ({error:?})",
            selected.generation
        ))),
    };
    let units = Files::new(DeviceStore(&image), &selected, root, false)
        .map(|files| files.free_capacity().1)
        .map_or_else(|_| "?".to_string(), |units| units.to_string());
    Some(("RS1", format!(
        "recovery-space generation {}: B={} U={units}: no certified writable cleanup schedule ({error:?})",
        selected.generation, selected.free_blocks
    )))
}

/// Whether the evaluator's `error` restates a format error: a tree node it
/// could not decode or verify, which the format checks name. A refusal of
/// the store (the evaluator's metered store maps its work limit to
/// `btree::Error::Store`) or a read that failed for another cause than
/// verification is not explained by a format finding (#3634 review).
fn restates_format_error(error: &service::Error) -> bool {
    use breenfs::btree::{Error as Tree, ReadCause, ReadFailure};
    matches!(error, service::Error::Tree(
        Tree::Format(_) | Tree::InvalidNode | Tree::PayloadTooLarge | Tree::HeightLimit
            | Tree::Read(ReadFailure { cause: ReadCause::Verification, .. })
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use breenfs::btree::{Error as Tree, ReadCause, ReadFailure};

    #[test]
    fn only_an_undecodable_or_unverified_node_restates_a_format_error() {
        let read = |cause| service::Error::Tree(Tree::Read(ReadFailure { cause, addr: 9 }));
        assert!(restates_format_error(&service::Error::Tree(Tree::InvalidNode)));
        assert!(restates_format_error(&read(ReadCause::Verification)));
        assert!(!restates_format_error(&service::Error::Tree(Tree::Store)), "a work-limit refusal");
        assert!(!restates_format_error(&read(ReadCause::Device)));
        assert!(!restates_format_error(&service::Error::RecoverySpace));
    }
}
