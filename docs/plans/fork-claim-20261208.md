# Fork claim: claimed apart from copying (2026-12-08)

Ruling DEV-305(5c). Issue #3616.

## The defect

A fork takes its claim on the parent's address space (`memory::fork_copy::CopyClaim::take`)
under PROCESS_MANAGER in `begin_fork`. It then releases PROCESS_MANAGER and asks for the
parent's mapping lock exclusive and its page-table lock (`ForkCopy::copy`,
`AddressSpace::change`). The claim stays set while the fork waits for those locks.

Two checks read the claim:

- each of the 16 mutating `ProcessPageTable` methods starts with `assert_unclaimed`, which panics with
  "page table changed while a fork copies it" when the claim is set;
- each waiting reader (`get_page_info`, `translate`, `translate_page`, `next_mapped_page`,
  the walks) starts with `await_copy`, which spins until the claim ends.

A thread of the parent that holds the mapping lock (a fault holds it shared; mmap, munmap,
mprotect and madvise hold it exclusive) and the page-table lock can meet a claim that landed
after it took those locks. The copy cannot run then: it waits for the locks that thread holds.
So:

- on ARM64 the copy-on-write fault reaches `resolve_cow_write`, whose `assert_unclaimed`
  panics; an anonymous first touch reaches `map_page` and panics the same way;
- on x86 the copy-on-write fault's lookup (`get_page_info`) spins in `await_copy` at a raised
  preemption depth, and the fork waits for the lock it holds: neither ends. munmap and
  mprotect walk with `next_mapped_page` and spin the same way.

The reproduction is the host test
`tools/pagetable-host-tests/src/fork_claim_checks.rs`, which drives the kernel's own
`fork_copy.rs` and `address_space_core.rs`: a holder of the mapping lock meets a claim taken
after it, and both checks are run in that state.

## What the claim protects since E2.8

A `ProcessPageTable` of a published address space is reached through its page-table lock
(`AddressSpace::tables`), or by its sole owner (an unpublished table). The copy holds that lock
from before it reads the parent's first descriptor until after it lowers the last one and
flushes. So no other CPU can read or change the parent's tables while the copy runs, whatever
it checks. The claim now does two things:

1. It tells a PROCESS_MANAGER holder to back off (`after_fork_copy`) instead of spinning on the
   page-table lock, with PROCESS_MANAGER held, for the whole copy. Claims appear only under
   PROCESS_MANAGER, so a holder that sees no claim does not see one appear.
2. With `FORMING`, it covers the child table from the claim to its publication.

Neither needs a holder of the mapping lock to stop. The checks in `assert_unclaimed` and
`await_copy` are stricter than the invariant they guard. They stop any thread that holds the
locks while a fork waits for them.

## The change: claimed apart from copying

Option 2 of #3616. Option 1, taking the mapping lock before the claim, would take
PROCESS_MANAGER while holding the mapping lock. The documented lock order forbids that
(`address_space_core.rs`). It also deadlocks with `AddressSpace::retire_tables`, which spins on
the mapping lock while it holds PROCESS_MANAGER.

`fork_copy` keeps two states per CPU:

- **claimed** (`CLAIMS`, unchanged): set by `CopyClaim::take` under PROCESS_MANAGER, cleared by
  `end_copy`. `claimed(root)` and `wait_for_claim(root)` (the old `copying` and `wait`) serve
  the PROCESS_MANAGER back-off (`after_fork_copy`) and the resident census, as before.
- **copying** (`COPYING`, new): set by `CopyClaim::begin_copy` once `ForkCopy::copy` holds
  the parent's mapping lock exclusive and its page-table lock, and cleared by
  `CopyClaim::finish_copy` before it releases them (`end_copy` and `Drop` clear it too, in
  case of an unwind).

`ProcessPageTable::assert_unclaimed` now calls `fork_copy::assert_no_copy`, and `await_copy`
calls `fork_copy::wait_for_copy`. Both read **copying**. A holder of the page-table lock on another CPU
does not see copying set, because the copy sets it only while it holds that lock. So:

- the mutators no longer panic for a claim that is only waiting. They still panic if the copying
  CPU itself changes its parent's table through a mutator during the copy, or if code reaches a
  table outside its lock;
- the readers no longer spin for a waiting claim. `wait_for_copy` still refuses a CPU that
  waits for its own copy.

The rest stays as it was: the order of `begin_fork`, the copy and `finish_fork`, the lock order,
and `FORMING`.

## What this leaves alone

- The `leaf_under_mapping_lock` and `next_mapped_page_under_mapping_lock` sites (#3615,
  #3617, and this branch's commit for DEV-305(5b)) stay, and
  `tests/mapping_lock_copy_wait_structure.rs` keeps checking them. Under this protocol their
  waits would end at once, but a mapping-lock holder still has no reason to wait.
- A PROCESS_MANAGER holder that ignores a claim and takes the page-table lock waits for the copy
  with PROCESS_MANAGER held. That is a stall, not a deadlock, because the copy takes no
  PROCESS_MANAGER until it ends, and it was so before this change. What changes is the case
  where such a holder gets the page-table lock before the copy does: its mutator used to panic,
  and now it makes its change, which the copy then reads whole under the lock.

## Evidence

- Host: `fork_claim_checks.rs` reproduces the defect: with the guard reverted to the old predicate it fails (the guard reads the claim), and it
  passes on the split. The check that fails first is `assert_no_copy`, with the kernel's panic
  message.
- Structure: `tests/mapping_lock_copy_wait_structure.rs`, unchanged in meaning.
- One ARM64 console suite boot at the branch head.

## 2026-12-29: a claim has a place of its own

`AddressSpace::change` may park, so a fork that waits for the mapping lock can leave its CPU with its
claim set. With one claim per CPU, the next fork on that CPU then panicked the kernel: "a fork waited for
its own claim" for a thread of the same process, and "a CPU makes one fork copy at a time" for another
process. Two threads that fork while three others write to memory did it in seconds
(`cow_stress_test`). `CLAIMS` and `FORMING` now have a place for each fork, `COPYING` stays per CPU
because a copy does not park, and a fork that waits for another gives its CPU up.

Two rules follow, both from the review of that change:

- **One way to wait.** Whoever finds a fork under way waits with `wait_for_claim` or
  `wait_for_child`, which give the CPU up. A loop of `yield_current` does not: in a system call
  it only asks for a switch later, so on one CPU the fork never gets its turn.
- **A child is found at every moment.** Its mappings are published with the binding, but its row comes
  later. A revocation that finds no row for a space therefore asks `forming` in the same hold of
  PROCESS_MANAGER. If the child is being formed, it waits and looks again; `tests/fork_races_test.py`
  puts the publication at each point between the steps.

## 2026-12-30: a walk over every address space

A resize of a shared-memory object and the end of a window's claim take pages away from every process.
They walked the processes by number, and waited until no fork was under way. But a process number does not
say when its process was made: numbers come around, and clone3(2) can choose one. So a child could be
published behind the walk with a page that its parent had yet to lose. Both now walk by
`AddressSpace::id`, which only goes up, one space in each hold of PROCESS_MANAGER. A child's space has a
higher number than its parent's, so the walk still has it ahead, and waits for a fork only when its child
comes next (`forming_between`). The file map walks its bindings, whose numbers also only go up.
