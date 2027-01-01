# When a BreenFS volume becomes read-only

A mounted volume stops taking changes for one of two reasons: what is on the disk is damaged, or a write can no longer
be trusted. Damage is a wrong checksum, a structure that contradicts itself, or a block of the trees that the disk
cannot read. A write is not trusted after the disk failed it, or after a change stopped halfway and cannot be undone.

Everything else is an error of the one call that met it. No memory, a full table, a limit of ours, no space, and a
request that ended before the disk took it (an interrupted or expired wait for its turn) leave the volume writable. A
commit that meets one of them starts again later, and what it was to write stays in memory.

`btree::ReadCause::refused` says which disk requests ended before the disk took them, `refusal` in `vfs.rs` which
errors of a step of a commit mean "again later", and `latches_on_read` which errors are damage. A new error belongs in
one of them.

## The places

The branch is the word after `branch=` in the kernel's log line. *Again* is what the same place does for a refusal.

| Branch | The volume becomes read-only when | Again |
|---|---|---|
| `observed-metadata`, `edited` | a tree block that a call needs is damaged or cannot be read. Pending changes are written out first when they can be. | the call fails |
| `write-read-metadata`, `resize-read-metadata`, `writeback-read-metadata` | the same, for a block that the edit of a page needs | the call fails |
| `edited-partial` | a change of the trees stopped after its first part | memory and space are taken before the first part |
| `write-pages`, `write-inode`, `resize-inode`, `writeback-inode` | the pages have the new bytes, and the inode's part failed | memory, space, and the reads are taken before the pages change |
| `unfunded-edit` | a change is made, needs more blocks than it reserved, and the volume does not have them | it takes the rest from the free blocks |
| `service-mappings` | the worker cannot stage the pages of a mapping, because the disk failed or is damaged | the pages stay dirty for a later pass |
| `freeze`, `deferred-namespace`, `restart-preparation`, `front-apply`, `apply-touches`, `drain-dirty`, `prepare-reap`, `prepare-files`, `open-next-generation`, `rollback-indexes` | a step that prepares a commit finds damage, or finds no room although its changes reserved it | the commit is prepared again |
| `publish` | the disk failed a write or a flush of a commit | before the first superblock, the commit is written again from its start; a superblock write is made again in place, up to 64 times |
| `replay-open-generation` | the changes made during a commit cannot be carried over to the next one | they are carried over again |
| `journal-append` | the disk failed a write or the flush of a journal entry | `fsync` makes a commit instead |
| `parked` | the volume is already read-only, or stops, while a commit waits to be made again | |
| `shutdown-sync` | the machine goes down and the last commit did not end, or the disk failed it | an unmount that cannot end now, whichever of its steps ran out of time or was refused, returns the error. The volume stays mounted and writable, with its changes and the stores of its mappings, and a later unmount writes them. A scrub that ran is canceled |

A superblock write that is refused 64 times in a row counts as failed: one ring of superblocks can name the new
commit by then, so it can be neither finished nor taken back.

A disk that does not come back after a reset has failed.

## At the mount

Besides a mount that asks for it, a volume is read-only from the start in two cases
([2.5 and 2.8 of the design](breenfs-design.md#25-transactions-commit-and-recovery)). Its journal is not valid. Or it
has one root and fewer free blocks than it needs to be changed safely (R0), and the search for a cleanup that brings
them back, which is limited in time and memory, found none. Nothing is written to it then, so a later mount decides
again. No memory fails the mount itself, with ENOMEM.
