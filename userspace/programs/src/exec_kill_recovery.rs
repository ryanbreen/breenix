#[derive(Clone, Copy)]
pub(crate) struct ExecMemory {
    pub heap_free_kb: u64,
    pub page_tables: u64,
}

pub(crate) fn recovered(before: ExecMemory, after: ExecMemory, heap_slack_kb: u64) -> bool {
    before.heap_free_kb.saturating_sub(after.heap_free_kb) <= heap_slack_kb
        && after.page_tables <= before.page_tables
}

#[cfg(test)]
mod tests {
    use super::{recovered, ExecMemory};

    #[test]
    fn held_execs_must_return_their_page_table_frames() {
        let before = ExecMemory {
            heap_free_kb: 1024,
            page_tables: 128,
        };
        let mut after = ExecMemory {
            heap_free_kb: before.heap_free_kb - (16_u64 * 464).div_ceil(1024),
            page_tables: before.page_tables + 16,
        };
        assert!(
            !recovered(before, after, 256),
            "one leaked frame per killed exec passed"
        );

        after.page_tables = before.page_tables + 1;
        assert!(
            !recovered(before, after, 256),
            "one retained page-table frame passed"
        );
        after.page_tables = before.page_tables;
        assert!(recovered(before, after, 256));
    }
}
