#!/usr/bin/env python3
"""Compile the guest's root contracts on the host, without a boot."""
import os
import re
import subprocess
import sys
import tempfile
import unittest
from ui_idle_capture_test import function
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(ROOT / 'scripts/metal'), str(ROOT / 'scripts')]
import metal_root
import test_image

COOKIE_RECEIPT = '/usr/libexec/breenix/test/dir-blocks-count'


class RootExpectationsTest(unittest.TestCase):
    def test_tests_disk(self):
        """What scripts/test_image.py adds to a disk, on both block sizes, with the folder of the cookie case."""
        mke2fs, debugfs, e2fsck = metal_root.require_e2fsprogs('mke2fs', 'debugfs', 'e2fsck')
        tools = Path(os.environ.get('BREENFS_TOOLS_DIR', ROOT / 'tools/breenfs/target/release'))
        for block_size, expected in ((1024, 15), (4096, 60)):
            with self.subTest(block_size=block_size), tempfile.TemporaryDirectory() as tmp:
                tree, programs, image = (Path(tmp) / name for name in ('tree', 'programs', 'root.img'))
                for folder in ('etc/breenix', 'root', 'sbin', 'usr/sbin', 'usr/libexec/breenix'):
                    (tree / folder).mkdir(parents=True)
                for name, text in (('passwd', 'root:x:0:0::/root:/bin/bsh\n'), ('group', 'root:x:0:\nwheel:x:10:\n'),
                                   ('shadow', 'root:!:::::::\n')):
                    (tree / 'etc' / name).write_text(text)
                programs.mkdir()
                (programs / 'suite-smoke.elf').write_bytes(b'smoke')
                # BreenFS needs at least 16,384 4 KiB blocks (design 2.9).
                subprocess.run([mke2fs, '-q', '-t', 'ext2', '-b', str(block_size), '-d', str(tree), '-F', str(image),
                                str((64 << 20) // block_size)], check=True, capture_output=True)
                test_image.add(image, programs)
                subprocess.run([e2fsck, '-fn', str(image)], check=True, capture_output=True)

                def ask(command):
                    return subprocess.run([debugfs, '-R', command, str(image)], check=True, capture_output=True).stdout
                names = [line.split(b'/')[5].decode() for line in ask('ls -p ' + COOKIE_RECEIPT.removesuffix('-count')).split(b'\n') if line]
                self.assertEqual(sorted(set(names) - {'', '.', '..'}), [f'{i:0200d}' for i in range(expected)])
                self.assertEqual(ask('cat /usr/sbin/suite-smoke'), b'')
                self.assertEqual(ask('cat /sbin/suite-smoke'), b'smoke')
                self.assertIn(b'uw:x:2003:2003:', ask('cat /etc/passwd'))
                self.assertIn(b'wheel:x:10:uw\n', ask('cat /etc/group'))
                self.assertRegex(ask('stat /etc/breenix/test-users/ua').decode(), r'Mode:\s+0700[^$]*User:\s+2001\s+Group:\s+2001')
                self.assertRegex(ask('stat /etc/shadow').decode(), r'Mode:\s+0600')
                metal_root.convert_breenfs(image, tools, debugfs)
                receipt = subprocess.check_output([str(tools / 'breenfs-extract'), str(image), 'cat', COOKIE_RECEIPT])
                self.assertEqual(receipt, f'{expected}\n'.encode())

    def test_root_contracts(self):
        # Read the same receipt through the production case's count expression.
        case = (ROOT / 'userspace/programs/src/suite_directories.rs').read_text()
        case = case.split('fn readdir_cookie_blocks() -> CaseResult {', 1)[1]
        count = re.search(r'let n = ([^;]+);', case)
        self.assertIsNotNone(count, 'cookie case fixture count not found')
        expression = count.group(1).replace(f'"{COOKIE_RECEIPT}"', 'receipt')
        stats_fields = function('userspace/programs/src/suite_files_io.rs', 'fn stats_fields(')
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / 'expectations.rs'
            source.write_text(f'''
#[path = "{ROOT}/userspace/programs/src/filesystem_root.rs"]
pub mod filesystem_root;
#[path = "{ROOT}/userspace/programs/src/root_expectations.rs"]
pub mod root_expectations;
#[path = "{ROOT}/userspace/programs/src/breenfs_statfs_space.rs"]
pub mod breenfs_statfs_space;
use breenfs_statfs_space::SpaceInputs;
use filesystem_root::RootFs;
use root_expectations::{{for_root, CookieEncoding}};

type CaseResult = Result<(), String>;
fn root_contract() -> Result<root_expectations::Expectations, String> {{ Ok(for_root(RootFs::Ext2)) }}
fn check(ok: bool, message: &str) -> CaseResult {{ if ok {{ Ok(()) }} else {{ Err(message.into()) }} }}
{stats_fields}

fn fixture_entries(receipt: &str) -> Result<usize, String> {{
    let _ = receipt;
    Ok({expression})
}}

fn main() {{
    let receipt = std::env::args().nth(1).unwrap();
    for (block, entries) in [(1024, 15), (4096, 60)] {{
        std::fs::write(&receipt, format!("{{entries}}\\n")).unwrap();
        assert_eq!(fixture_entries(&receipt).unwrap(), entries,
            "fixture count from the {{block}}-byte seed");
    }}
    let ext2 = for_root(RootFs::Ext2);
    assert!(ext2.reuses_inode_numbers);
    assert_eq!(ext2.directory_size(12288, 60), 12288);
    assert_eq!(ext2.cache_block_bytes, 512);
    assert_eq!(ext2.statfs_magic, 0xef53);
    // Current sparse pointer-depth, dense shrink and regrowth expectations.
    assert_eq!(ext2.blocks(4, 6, 8), 80);
    assert_eq!(ext2.blocks(3, 3, 8), 48);
    assert_eq!(ext2.blocks(2, 1, 8), 24);
    assert_eq!(ext2.blocks(129, 1, 8), 1040);
    assert_eq!(ext2.blocks(1, 0, 8), 8);
    assert_eq!(ext2.blocks(0, 0, 8), 0);

    assert_eq!(ext2.cookie_encoding, CookieEncoding::ByteOffsets);
    assert!(ext2.cookies_match(&[12, 24, 4200, 4408], 4096, 2));
    assert!(!ext2.cookies_match(&[12, 24, 200, 408], 4096, 2));
    assert_eq!(ext2.reserve_blocks(16384), 0);
    let mut statfs = [0xef53, 4096, 16384, 8000, 8000, 100, 90, 0, 255, 4096, 0x20, 0, 0, 0, 0];
    assert_eq!(stats_fields(&statfs, None), Ok(()));
    statfs[4] -= 1;
    assert!(stats_fields(&statfs, None).is_err());
    assert!(ext2.inode_capacity(100, 90));
    assert!(!ext2.inode_capacity(0, 0));

    let breenfs = for_root(RootFs::Breenfs);
    assert!(!breenfs.reuses_inode_numbers);
    // Design 2.3: size counts names, excluding synthetic dot entries.
    assert_eq!(breenfs.directory_size(12288, 60), 60);
    assert_eq!(breenfs.directory_size(4096, 0), 0);
    // Design 1.2 and 2: verified buffers contain native 4096-byte blocks.
    assert_eq!(breenfs.cache_block_bytes, 4096);
    assert_eq!(1048576 / breenfs.cache_block_bytes, 256);
    assert_eq!(1048576 / ext2.cache_block_bytes, 2048);
    // Design 2.3 and F7: st_blocks counts mapped data, no pointer blocks.
    assert_eq!(breenfs.blocks(4, 6, 8), 32);
    assert_eq!(breenfs.blocks(3, 3, 8), 24);
    assert_eq!(breenfs.blocks(2, 1, 8), 16);
    assert_eq!(breenfs.blocks(129, 1, 8), 1032);
    assert_eq!(breenfs.blocks(1, 0, 8), 8);
    assert_eq!(breenfs.blocks(0, 0, 8), 0);
    assert_eq!(breenfs.cookie_encoding, CookieEncoding::DirectoryIndexes);
    assert!(breenfs.cookies_match(&[1, 2, 3, 4, 5], 4096, 3));
    assert!(!breenfs.cookies_match(&[1, 2, 3, 3, 5], 4096, 3));
    assert!(!breenfs.cookies_match(&[1, 2, 3, 4, 6], 4096, 3));
    assert!(!breenfs.cookies_match(&[0, 2, 3], 4096, 1));
    // Design 2.8: total/200, clamped to 16 MiB..1 GiB, plus outstanding grants.
    let available_less = |beside, free, total, charged| SpaceInputs {{
        durable_generation: 1,
        free,
        pending: 0,
        reserve: breenfs.reserve_blocks(total),
        charged,
        service: 0,
        beside,
        single_root: None,
    }}.available();
    let available = |free, total, charged| available_less(0, free, total, charged);
    assert_eq!(available(8000, 16384, 17), Ok(3887));
    assert_eq!(available(100000, 10000000, 7), Ok(49993));
    assert_eq!(available(1000000, 100000000, 0), Ok(737856));
    assert!(available(4095, 16384, 0).is_err());
    assert_eq!(available_less(100, 8000, 16384, 17), Ok(3787));
    assert_eq!(available_less(100, 4150, 16384, 17), Ok(0));
    assert!(breenfs.inode_capacity(0, 0));
    assert!(!breenfs.inode_capacity(100, 90));
    // Design 2.1: filesystem identity, also required for a contained FIFO.
    assert_eq!(breenfs.statfs_magic, u64::from_le_bytes(*b"BREENFSS"));
}}
''')
            binary = Path(tmp) / 'expectations'
            subprocess.run(['rustc', '--edition=2021', '-Dwarnings',
                            str(source), '-o', str(binary)], check=True)
            subprocess.run([str(binary), str(Path(tmp) / 'dir-blocks-count')], check=True)


if __name__ == '__main__':
    unittest.main()
