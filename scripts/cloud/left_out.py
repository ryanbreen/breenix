#!/usr/bin/env python3
"""The files that a machine on the internet does not take from the programs of the x86-64 server.

google-image leaves them out of the image. `bdev sync-userland` leaves them out for a host whose configuration has
"cloud": true: it gives paths on stdin, one in each line, and reads back those to leave out. With --services it gives
the service table, and reads back the machine's. The table is left out too, unless --takes-services says that the
caller does that: an older bdev would install the server's.
"""
import re
import sys

# Test programs, some of which hold a key that is published with their source.
TEST_PROGRAM = re.compile(r'btest|bbench|fixtured|exec_smoke_target|spawn_smoke_target|gpu-exec-probe|hello_\w+'
                          r'|\w+_(?:oracle|smoke|smoke_target|stress|supervisor)')
TEST_FOLDERS = ('/usr/libexec/breenix/test', '/usr/libexec/breenix/deep')
# The defaults that init brings a changed /etc from. google-image writes these for the one machine; the rest are the
# server's, as any machine has them.
FACTORY = '/usr/share/factory/etc/'
OWN_ETC = ('passwd', 'group', 'shadow', 'hostname', 'hosts', 'resolv.conf', 'breenix/sntp-servers')
TABLE = FACTORY + 'breenix/services'
# A machine without a screen starts neither the login screen nor the logins on its other terminals. The rest is for
# test images, and for the shares of a home network.
SERVICES = {'bdm', 'bssh-oracle', 'shares', *(f'getty-tty{n}' for n in range(2, 7))}


def is_test(path):
    folder, _, name = path.rpartition('/')
    return (folder == '/sbin' and name.startswith('suite-')
            or folder in ('/usr/bin', '/usr/libexec/breenix') and TEST_PROGRAM.fullmatch(name) is not None
            or folder == '/usr/libexec/breenix' and ('_test' in name or name == 'first-look')
            or path.startswith(tuple(test + '/' for test in TEST_FOLDERS)))


def left_out(path):
    return is_test(path) or path.startswith(FACTORY) and path[len(FACTORY):] in OWN_ETC


def services(table):
    """The service table without the stanzas that this machine leaves out."""
    stanzas = re.split(r'(?m)^(?=\[)', table)
    kept = [stanza for stanza in stanzas[1:] if stanza[1:stanza.index(']')] not in SERVICES]
    # The comment above a stanza stands at the end of the one before it, so all comments go.
    return ('# The services of a machine without a screen. Format: libs/libbreenix/src/services.rs.\n\n'
            + '\n'.join(re.sub(r'(?m)^(?:#.*)?\n', '', stanza) for stanza in kept))


if __name__ == '__main__' and sys.argv[1:] == ['--services']:
    sys.stdout.write(services(sys.stdin.read()))
elif __name__ == '__main__':
    without = () if sys.argv[1:] == ['--takes-services'] else (TABLE,)
    sys.stdout.writelines(line for line in sys.stdin if left_out(path := line.rstrip('\n')) or path in without)
