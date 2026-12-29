#!/usr/bin/env python3
"""Write the root certificates that programs trust for TLS as DIRECTORY/ca-certificates.crt.

  ca-certificates.py DIRECTORY

The file is PEM, as Debian's /etc/ssl/certs/ca-certificates.crt. It has what
libs/libbreenix/src/x509/ca-certificates.der has, which stays the one copy in the repository.
"""
import base64
from pathlib import Path
import sys

STORE = Path(__file__).resolve().parents[1] / 'libs/libbreenix/src/x509/ca-certificates.der'


def certificates(store):
    """Each certificate of the file, which is a SEQUENCE in DER."""
    while store:
        length, head = store[1], 2
        if length & 0x80:
            head += length & 0x7f
            length = int.from_bytes(store[2:head], 'big')
        size = head + length
        if store[0] != 0x30 or size > len(store):
            sys.exit(f'ca-certificates: {STORE} is not a list of certificates')
        yield store[:size]
        store = store[size:]


def main():
    if len(sys.argv) != 2:
        sys.exit('usage: ca-certificates.py DIRECTORY')
    lines = ['# The root certificates of Mozilla, under the Mozilla Public License 2.0. Their notice is',
             '# /usr/share/doc/breenix/libs/libbreenix/src/x509/ca-certificates.NOTICE.']
    for der in certificates(STORE.read_bytes()):
        text = base64.b64encode(der).decode()
        lines += ['-----BEGIN CERTIFICATE-----', *(text[at:at + 64] for at in range(0, len(text), 64)),
                  '-----END CERTIFICATE-----']
    file = Path(sys.argv[1]) / 'ca-certificates.crt'
    file.write_text('\n'.join(lines) + '\n')
    file.chmod(0o644)


if __name__ == '__main__':
    main()
