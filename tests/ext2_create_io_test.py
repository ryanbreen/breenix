"""Count production ext2 namespace-create transfers and undo writes."""
from fixtures.ext2_host_cases import run


if __name__ == '__main__':
    run('create_io::create_writes_only_changed_counts_and_restores_after_error')
