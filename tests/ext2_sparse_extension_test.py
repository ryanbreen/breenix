"""Check sparse extension and hole reads against the production ext2 module."""
from fixtures.ext2_host_cases import run


if __name__ == '__main__':
    run('create_io::extending_and_reading_holes_transfers_no_disk_blocks')
