//! fallocate(2) on the ordinary BreenFS COW and page-cache paths.
use super::*;

const BLOCK: u64 = BLOCK_SIZE as u64;
static ZERO: [u8; BLOCK_SIZE] = [0; BLOCK_SIZE];

impl<W: Wait + 'static> BreenFs<W> {
    pub(super) fn allocate_range(
        &self,
        node: &VNode,
        mode: u32,
        offset: u64,
        len: u64,
        clear_setid: bool,
    ) -> Result<(), Errno> {
        falloc::validate(mode)?;
        if len == 0 {
            return Err(Errno(EINVAL));
        }
        let end = offset
            .checked_add(len)
            .filter(|&end| end <= (1 << 63) - BLOCK)
            .ok_or(Errno(EFBIG))?;
        let state = self.admit_data(node.ino, 0, Split::No, CostOp::Resize)?;
        let mut state = self.finish_trim(CostOp::Resize, state, node.ino, end, Split::No, 0)?;
        let size = state.regular(node.ino)?.size;
        drop(state);
        let keep = mode & falloc::KEEP_SIZE != 0;
        let punch = mode & falloc::PUNCH_HOLE != 0;
        let zero = mode & falloc::ZERO_RANGE != 0;
        let mut at = offset;
        while at < end {
            let base = at / BLOCK * BLOCK;
            let stop = end.min(base + BLOCK);
            if punch && at == base && stop == base + BLOCK {
                at = self.punch_blocks(node, at, end / BLOCK * BLOCK, clear_setid)?;
                continue;
            }
            let mut state = self.admit_data(node.ino, BLOCK, Split::No, CostOp::Resize)?;
            if !zero {
                let mapped = node
                    .map
                    .dirty_indexes(base / BLOCK, base / BLOCK + 1)
                    .next()
                    .is_some();
                let backed = mapped || state.page(node.ino, base / BLOCK).is_some() || {
                    let result = state.files.backs(node.ino, base);
                    state.observed(result)?
                };
                // An allocation preserves data. A partial punch in a hole
                // leaves it sparse. Growth into a reserved tail needs EOF.
                if backed != punch {
                    if !keep && stop == end && end > size {
                        at = end - 1;
                    } else {
                        at = stop;
                        continue;
                    }
                }
            }
            let req = WriteReq {
                at: WriteAt::Offset(at),
                limit: u64::MAX,
                clear_setid,
            };
            self.write_part(
                CostOp::Resize,
                state,
                node,
                req,
                ZERO[..(stop - at) as usize].into(),
                keep,
                false,
            )
            .map_err(WriteError::errno)?;
            at = stop;
        }
        Ok(())
    }

    /// Run after older data has landed so neither replay nor dirty writeback
    /// can put a removed extent back. Skip sparse gaps without walking pages.
    fn punch_blocks(
        &self,
        node: &VNode,
        start: u64,
        end: u64,
        clear_setid: bool,
    ) -> Result<u64, Errno> {
        let ino = node.ino;
        let admit = || self.admit_data(ino, 0, Split::No, CostOp::Resize);
        let (mut state, plan) =
            self.reserve_with_pressure(CostOp::Resize, admit()?, admit, |state| {
                if state.files.log.is_some()
                    || state.pending.is_some()
                    || state.page_indexes(ino).next().is_some()
                {
                    return Err(AdmissionError::ReleaseViewBusy);
                }
                let mut inode = state.regular(ino)?;
                let next = state.files.seek_region::<ops::Error>(
                    ino,
                    end,
                    start,
                    true,
                    node.map.dirty_indexes(start / BLOCK, end / BLOCK),
                );
                let Some(first) = state.observed(next)? else {
                    return Ok(None);
                };
                let last = end.min(first + ops::TRIM_BATCH as u64 * BLOCK);
                state.root_change(ino, &self.inner.root_frozen)?;
                // The punch is staged and planned before its space is reserved,
                // and applied only when the caller has the grant. A refusal of
                // either leaves the open transaction as it was, so the attempt
                // can be made again after a commit frees space.
                let mut removed = 0;
                let prepared = state.files.files.prepare(|files| {
                    removed = files.remove_range(ino, first, last)?;
                    inode.nblocks = inode.nblocks.checked_sub(removed).ok_or(ops::Error::EIO)?;
                    inode.ctime = now();
                    inode.mtime = inode.ctime;
                    if clear_setid {
                        inode.mode &= !content_privilege(inode.mode);
                    }
                    files.put_inode(ino, inode)
                });
                let (_, prepared) = state.observed(prepared)?;
                let grant = state.reserve_trim_batch(ino, first)?;
                Ok(Some((first, last, removed, grant, prepared)))
            })?;
        let Some((first, last, removed, grant, prepared)) = plan else {
            return Ok(end);
        };
        // A hole has no DATA record. Force fsync to use the checkpoint.
        if let Some(records) = state.files.journal.as_mut() {
            records.refused = true;
        }
        let result = state.files.files.apply_prepared(prepared);
        state.finish_metadata(&[ino], grant, result)?;
        state.released = state.released.saturating_add(removed);
        node.map.commit_punch(first / BLOCK, last / BLOCK);
        node.map.note_change(state.open_generation());
        Ok(last)
    }
}
