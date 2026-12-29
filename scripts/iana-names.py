#!/usr/bin/env python3
"""Write /etc/services and /etc/protocols from IANA's registries.

    scripts/iana-names.py SERVICES.csv PROTOCOLS.csv DATE

The files are service-names-port-numbers.csv and protocol-numbers-1.csv, from
https://www.iana.org/assignments/, and DATE is the day that they were fetched.
"""
import csv
import sys
from pathlib import Path

ETC = Path(__file__).resolve().parents[1] / 'userspace/programs/share/etc'
TERMS = '''\
# {what}, from the registry of IANA as it was on {date}:
# {url}
# IANA and the IETF give any rights that they have in it to the public domain (CC0 1.0):
# https://www.iana.org/help/licensing-terms
'''


def rows(path):
    with open(path, encoding='utf-8-sig', newline='') as file:
        return list(csv.DictReader(file))


def services(path):
    names = {}
    for row in rows(path):
        name, ports = row['Service Name'], row['Port Number']
        if not name or not ports:
            continue
        first, _, last = ports.partition('-')
        # A range of ports without a protocol is for both.
        for protocol in [row['Transport Protocol']] if row['Transport Protocol'] else ['tcp', 'udp']:
            for port in range(int(first), int(last or first) + 1):
                known = names.setdefault((port, protocol), [])
                if name not in known:
                    known.append(name)
    order = ['tcp', 'udp', 'sctp', 'dccp']
    for (port, protocol), known in sorted(names.items(), key=lambda row: (row[0][0], order.index(row[0][1]))):
        yield ' '.join([known[0], f'{port}/{protocol}', *known[1:]])


def protocols(path):
    # The name that programs ask for to set an option of IP itself. The registry has HOPOPT at 0.
    yield 'ip 0 IP'
    for row in rows(path):
        name = row['Keyword'].removesuffix(' (deprecated)').strip().replace(' ', '-')
        if name and name != 'Reserved':
            yield ' '.join(dict.fromkeys([name.lower(), row['Decimal'], name]))


def main():
    source, numbers, date = sys.argv[1:]
    for name, what, url, note, lines in (
        ('services', 'The names of ports', 'https://www.iana.org/assignments/service-names-port-numbers',
         '# A second name for a port follows as an alias. Services without a port are not here.\n', services(source)),
        ('protocols', 'The protocols above IP', 'https://www.iana.org/assignments/protocol-numbers',
         '# Names are in small letters, with the spelling of the registry as an alias, and "-" for a\n'
         '# blank. ip, for IP itself, is not from there.\n', protocols(numbers))):
        (ETC / name).write_text(TERMS.format(what=what, date=date, url=url) + note + '\n'.join(lines) + '\n',
                                encoding='utf-8')


if __name__ == '__main__':
    main()
