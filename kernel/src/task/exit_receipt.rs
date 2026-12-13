//! The exit hook's retirement receipt choice. It reaches the row's tables only
//! through `ExitTables`, so it builds on the host.

/// The two ways an exiting row hands its tables to a retirement receipt.
pub(crate) trait ExitTables {
    type Pending;
    /// The row's remaining tables; a previous exit may have taken them.
    fn defer_remaining_tables(&mut self) -> Option<Self::Pending>;
    /// The row's address space and superseded roots.
    fn defer_process_resources(&mut self) -> Self::Pending;
}

/// Choose the exiting row's retirement receipt. `tables_only` is the
/// architecture's choice: ARM64 passes true and defers the remaining tables; x86_64
/// passes whether Phase 0 took the row's own space.
pub(crate) fn exit_reclaim<T: ExitTables>(
    process: &mut T,
    already_terminated: bool,
    deferred_release: bool,
    tables_only: bool,
) -> Option<T::Pending> {
    if already_terminated && !deferred_release {
        // Preserve the single-CoW-decref invariant: external
        // terminate() already released these leaves, and the
        // table's released mark keeps the receipt's walk from
        // releasing them again. Only its tables are left.
        process.defer_remaining_tables()
    } else if tables_only {
        // ARM64: clearing TTBR0 makes a root safe to defer, not cheap
        // to walk under PM. Publish the zombie before the
        // bounded reclaimer audits/releases its mapped leaves.
        // x86_64: a space Phase 0 took is retired or queued there.
        process.defer_remaining_tables()
    } else {
        // x86_64: otherwise the row's receipt is made here, as before.
        Some(process.defer_process_resources())
    }
}
