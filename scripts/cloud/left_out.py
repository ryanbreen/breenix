#!/usr/bin/env python3
"""What a person's system does not have, because only our tests need it.

`for_tests` names what no image has. scripts/test_image.py adds it to the tests' own image, and `bdev sync-userland`
takes it away from a machine that still has it. `left_out` names more: what a machine on the internet does not take
from the programs of the x86-64 server. google-image leaves that out, and so does a sync to a host whose configuration
has "cloud": true.

  left_out.py [--tests]   read paths, one in each line, and write those that are left out: of every system with
                          --tests, and of one on the internet without it
  left_out.py --ours      write the files and the accounts of the tests, as `file SHA256 PATH` and `account RECORD`
                          with tabs between them
"""
import hashlib
import re
import sys

# Test programs, some of which hold a key that is published with their source.
TEST_PROGRAM = re.compile(r'btest|bbench|fixtured|exec_smoke_target|spawn_smoke_target|gpu-exec-probe|hello_\w+'
                          r'|\w+_(?:oracle|smoke|smoke_target|stress|supervisor)')
TEST_FOLDERS = TEST, DEEP = '/usr/libexec/breenix/test', '/usr/libexec/breenix/deep'
# The files that the tests read in /, with the bytes that they expect.
ROOT_FILES = {
    '/empty.txt': b'',
    '/hello.txt': b'Hello from ext2!\n',
    '/lines.txt': b''.join(b'Line %d\n' % number for number in range(1, 16)),
    '/trunctest.txt': b'Truncate test file\n',
}
# The accounts of the users suite (docs/users/design.md, section 6), as /etc/passwd has them. No password works for one.
ACCOUNTS = ('sshtest:x:2000:2000:sshtest:/etc/breenix/test-ssh/home:/bin/sh',
            *(f'{name}:x:{number}:{number}:Users suite fixture:/etc/breenix/test-users/{name}:/bin/bsh'
              for name, number in (('ua', 2001), ('ub', 2002), ('uw', 2003), ('ud', 2004))))
# Which records of /etc the tests added, the private key and the homes of the accounts, and the keys that root takes.
FIXTURES = '/etc/breenix/test-fixtures'
SECRETS = ('/etc/breenix/test-ssh', '/etc/breenix/test-users', FIXTURES, '/root/.ssh')
# The copy that init brings a changed /etc from. Here it has this machine's accounts and services, not the server's.
FACTORY = '/usr/share/factory'


def folder_files(block=4096):
    """The files of the test folders with their bytes, on a disk with blocks of this size."""
    # A directory with entries in three blocks or more: names of one empty file, each with a record of 208 bytes.
    count = 3 * block // 208 + 1
    return {TEST + '/nested.txt': b'Nested file content\n',
            # They have all their blocks before a suite's case shrinks them against the clock.
            TEST + '/files-io-large-shrink': b'Z' * (129 * block),
            TEST + '/files-io-large-open': b'Z' * (129 * block),
            TEST + '/dir-blocks-count': b'%d\n' % count,
            **{f'{TEST}/dir-blocks/{number:0200d}': b'' for number in range(count)},
            DEEP + '/path/to/file/data.txt': b'Deep nested content\n'}


def under(path, folders):
    return path.startswith(tuple(folder + '/' for folder in folders)) or path in folders


def for_tests(path):
    folder, _, name = path.rpartition('/')
    return (folder in ('/sbin', '/usr/sbin') and name.startswith('suite-')
            or path in ROOT_FILES or under(path, TEST_FOLDERS + SECRETS))


def is_test(path):
    folder, _, name = path.rpartition('/')
    return (for_tests(path)
            or folder in ('/usr/bin', '/usr/libexec/breenix') and TEST_PROGRAM.fullmatch(name) is not None
            or folder == '/usr/libexec/breenix' and ('_test' in name or name == 'first-look'))


def left_out(path):
    return is_test(path) or under(path, (FACTORY,))


def main(arguments):
    if arguments == ['--ours']:
        for path, data in (ROOT_FILES | folder_files()).items():
            print('file', hashlib.sha256(data).hexdigest(), path, sep='\t')
        for record in ACCOUNTS:
            print('account', record, sep='\t')
        return
    if arguments not in ([], ['--tests']):
        sys.exit(__doc__)
    chosen = for_tests if arguments else left_out
    sys.stdout.writelines(line for line in sys.stdin if chosen(line.rstrip('\n')))


if __name__ == '__main__':
    main(sys.argv[1:])
