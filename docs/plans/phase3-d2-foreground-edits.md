# Phase 3 D2 BreenFS foreground edits

Lane S, December 2, 2026. Code reference `0c371a51c`, with D4 merged.
This addendum follows the [phase 3 gap plan](phase3-gap-plan-20261201.md),
sections 5 S2, 6 and 7 row 9, and DEV-182(2).

## Three pull requests

1. **Prepare the restart copy outside mount exclusion (6 h).** Freeze N using
   the existing shared frozen layer and build the first preparation view
   after releasing the mount lock, using the same restart path as subsequent
   attempts. This targets the time a create or unlink can spend waiting for
   the worker. The freeze and install still transfer the generation's
   receipts and pages at their existing boundaries. This slice needs the
   DEV-39(2) decision below.
2. **Reduce work per decoded namespace edit (10 h).** Start with the
   multi-key edits for create and unlink. Share the reservation walk across
   edits to the same decoded path and reuse mutable private nodes and their
   item storage. Keep fallible planning ahead of the first visible edit.
   Preserve the existing split, merge and retirement rules and verify the
   committed bytes. Measure where the packing and planning cost remains
   before expanding this change to other operations.
3. **Carry N+1's copy-on-write nodes through N's install (14 h).** Replace
   replay onto a new Files view with a snapshot that shares unchanged
   decoded nodes. Resolve the distinction between scratch identities and
   disk addresses, and ensure that N's dirty drain, orphan work and SPACE
   settlement cannot lose or expose N+1 changes. Preserve generation
   visibility, reservation custody, crash ordering and the on-disk format.
   Decide the exact overlay and reconciliation design with evidence from
   the first two PRs.

Only PR 1 is in the present brief. D3 owns any format revision. Kernel
memory, syscall and architecture code and the libraries belong to lane P.

## PR 1 design fit

- `txn::EditStore` already stages decoded nodes. `btree::Edit::save` uses
  private pointers in this store, and `commit::fill` memoizes the encoded
  bytes and checksum by address within a successful preparation. The
  per-edit B-tree costs still include traversals for planning, packing,
  rebalancing and allocating. PR 1 has no predicted drop in node encodes.
- `BreenFs::freeze` calls `Files::fork_restartable` with the mount guard.
  `Transaction::copy_unfrozen` copies FREE, quarantine, DEAD, staged
  releases and refcount heads there. `Files::copy_state` also copies the
  orphan, changed-root and trim state. Frozen decoded nodes and allocation
  maps already move into a shared layer. `prepare_frozen` runs outside
  exclusion, and its existing retry path uses `restart_copy` on the immutable
  seed. That is the proposed first-attempt path too.
- **Decision needed under DEV-39(2).** DEV-88(3) explicitly requires
  reserving the space and Files copy before freeze and leaving N open
  if it is refused. If the worker takes this copy after freeze, the same
  refusal parks N and keeps its fsync receipts attached to N while new
  operations enter N+1. That changes the failure boundary even though both
  routes preserve acknowledged writes and wait for memory. Approve using
  the existing parked-generation policy for the first copy, or keep the
  pre-freeze refusal boundary and design a reservation that can be secured
  before freeze and consumed outside exclusion.
- The split above recommends the parked-generation path. The freeze keeps
  its fixed-size fallible allocations and the scratch-fork allocations
  ahead of transferring receipts. Preparation's copy comes from the
  same immutable N seed on every attempt. The worker waits for memory
  through the existing park path. This retains the current lock order,
  block allocator, encoder, publish fences and D4 adoption ordering.

## Checks for PR 1 after the ruling

Each check lands in its own commit before the fix. Use the existing host
recording device, explicit clock and lock events.

- Pause at the first restart copy. Recover the durable image there, then
  at the existing publication cuts after the node writes and flushes.
  Check which generation and names are visible at each cut. With an
  injected refusal at the copy, check the chosen retry boundary, N's
  outstanding receipt and the survival of an acknowledged foreground edit.
- Create and unlink a fixed sequence across two publications, with a
  fixed interleaving of N+1 edits. Compare the committed FS and SPACE bytes
  at both boundaries with the same sequence on main. Byte equality is
  expected because allocation order, tree edits and encoding are unchanged.
- Force a create to arrive while the worker makes its first copy. Count
  all foreground lock acquisitions, separately count acquisitions that
  park on the copy, and count calls to the node encoder in the foreground
  and through the successful commit. A warm direct create needs one
  acquisition and zero foreground encodes. The commit can encode each
  reachable private node once. The proposed main-red bound is zero
  acquisitions parked on the copy. Confirm this interpretation of the
  cost check with the ruling. The total acquisition count and the
  encoding count are expected to be equal on main and head for this slice.

Run the full BreenFS host test crate once at the final head, including the
existing crash-image and torture corpora. Build the ARM64 and x86-64 release
kernels. One ARM64 QEMU acceptance boot must complete small-files create,
stat and unlink plus fsync on writable BreenFS. The matched pair then uses
all rows and a separate Linux run in each half under the sitting lock.

## Prediction before measurement

PR 1 is expected to remove a small part of the foreground wait. The older
~40-acquisition count predates the pathname cache changes and measures the
whole create window. It does not isolate the copy. Model a 3% improvement
in unlink and create and a 0.6–0.7% spillover on fsync and hello-object.
The first two estimates budget around one microsecond per small-file
operation against the gap plan's 27–28 µs syscall measurements. The
spillover estimates are hypotheses for the small metadata share in those
rows. Use the plan's baseline and PR 1 ratio to set the expected log drop
before the sitting, then apply that drop to the measured before ratio.

| Row | Plan baseline | PR 1 predicted ratio | Whole D2 target | PR 1 share of D2 log drop |
| --- | ---: | ---: | ---: | ---: |
| `disk.unlink` | 8.09× | 7.85× | 3.39× | 3.5% |
| `disk.create` | 6.84× | 6.63× | 3.26× | 4.2% |
| `disk.fsync` | 3.11× | 3.09× | 2.84× | 7.1% |
| `compile.hello-object` | 1.49× | 1.48× | 1.37× | 8.0% |

Use the paired Linux runs for the regression and miss checks. Also
report both Breenix medians against these T-G reference medians. The
references pool ten receipts, five from each of the Linux series
`tg-main-20261202-a-linux` and `tg-main-20261202-b-linux`, identified with
`vigil-cli breenix bench show --json`. The receipt medians match the
individual series to their recorded precision.

| Row | Pooled Linux median | Linux sample range |
| --- | ---: | ---: |
| `disk.unlink` | 28.864350 ms | 24.920420–33.978731 ms |
| `disk.create` | 50.955389 ms | 49.066666–54.289251 ms |
| `disk.fsync` | 0.800138 ms/call | 0.702770–0.931311 ms/call |
| `compile.hello-object` | 12.077236 ms | 10.704796–23.623961 ms |
