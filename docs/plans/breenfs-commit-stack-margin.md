# BreenFS commit-worker stack margin

Issue #3567. DEV-269 records an ARM64 stack overflow during the #3572 boot
gate. The production guard walks from `commit_due` to the space-state copy
and orphan preparation, with their existing reserves. Both paths need
24 KiB free beyond those reserves. The boot stack also gets a separate
check through `reclaim_orphans`, `commit_prepared_files`, `write_prepared`
and `write_direct` for the multi-ROOT recovery write.

The freeze fork, receipt transfer, preparation, and write/install are
separate calls so the stack slots for their large `Files` values are live
only in the phase that needs them. Stale replay views are dropped in their
own call after mount exclusion ends. Freeze takes its refusable copies
before advancing the receipt boundary. Failed preparation still rolls
back the funded journal or leaves the seed for a retry.

Under DEV-39(2), keep the restartable `Files` and `Transaction` fork results
by value and return the prepared successor through the existing frozen heap
slot because the separate phase frames reduce the stack peak without adding
a heap request or changing checkpoint workspace accounting.

Validation uses the production ARM64 ELF and targeted host publication and
VFS tests, with ARM64 and x86-64 builds under DEV-30.
