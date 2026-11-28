"""Run the ext2 host crate's production reclaim cases against the disk seam."""
from fixtures.ext2_host_cases import run

CASES = [
    'ext2::reclaim_checks::orphan_tail_coalesces_bitmap_writes_within_the_transition_budget',
    'ext2::reclaim_checks::orphan_bitmap_batch_resumes_with_a_smaller_budget_and_a_new_allocation',
]


if __name__ == '__main__':
    run(*CASES)
