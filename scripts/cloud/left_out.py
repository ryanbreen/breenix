#!/usr/bin/env python3
"""The files that a machine on the internet does not take from the programs of the x86-64 server.

google-image leaves them out of the image. `bdev sync-userland` leaves them out for a host whose configuration has
"cloud": true: it gives paths on stdin, one in each line, and reads back those to leave out.
"""
import re
import sys

# Test programs, some of which hold a key that is published with their source.
TEST_PROGRAM = re.compile(r'btest|bbench|fixtured|exec_smoke_target|spawn_smoke_target|gpu-exec-probe|hello_\w+'
                          r'|\w+_(?:oracle|smoke|smoke_target|stress|supervisor)')
TEST_FOLDERS = ('/usr/libexec/breenix/test', '/usr/libexec/breenix/deep')
# The copy that init brings a changed /etc from. Here it has this machine's accounts and services, not the server's.
FACTORY = '/usr/share/factory'


def is_test(path):
    folder, _, name = path.rpartition('/')
    return (folder == '/sbin' and name.startswith('suite-')
            or folder in ('/usr/bin', '/usr/libexec/breenix') and TEST_PROGRAM.fullmatch(name) is not None
            or folder == '/usr/libexec/breenix' and ('_test' in name or name == 'first-look')
            or path.startswith(tuple(test + '/' for test in TEST_FOLDERS)))


def left_out(path):
    return is_test(path) or path == FACTORY or path.startswith(FACTORY + '/')


if __name__ == '__main__':
    sys.stdout.writelines(line for line in sys.stdin if left_out(line.rstrip('\n')))
