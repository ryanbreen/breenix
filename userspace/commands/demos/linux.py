#!/usr/bin/env python3
"""Run the demos' suite cases in the pinned Linux image and compare with the goldens.

    userspace/commands/demos/linux.py IMAGE BU        both command sets, against the goldens
    userspace/commands/demos/linux.py IMAGE --write   record the goldens from the reference tools

IMAGE is the one that tools/bcapture/linux.Dockerfile builds, with GNU patch added by
linux.Dockerfile here. BU is a static Linux
build of crates/bu. The first set is the image's own tools under bash --posix. The second
puts every command that BU has first on PATH and runs psh. The few demos commands that BU
links only on Breenix, such as ps, then still come from the image.

Both sets run as UID 1000, because a box's user is an ordinary one. Each also runs faults.sh,
which breaks one thing at a time around the demos and checks that they notice.

btest and breplay run one program from a private PATH, and a demo needs dozens.
"""
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import subprocess
import sys

HERE = Path(__file__).resolve().parent
# A demo's own `sh` has to be psh too. bu has no such name, so that one is a script.
OURS = """/bu --install /ours > /dev/null
printf '#!/ours/psh\\nexec /ours/psh "$@"\\n' > /ours/sh
chmod 755 /ours/sh
PATH=/ours:/usr/bin:/bin"""


def run(image, argv, bu=None, faults=False):
    mounts = ['-v', f'{HERE / "scripts"}:/demos:ro']
    if faults:
        # A box's user is in no group that may open an echo socket, icmp(7)'s default.
        mounts += ['-v', f'{HERE / "faults.sh"}:/faults.sh:ro', '--tmpfs', '/var/log:mode=1777',
                   '--sysctl', 'net.ipv4.ping_group_range=1 0']
    script = 'PATH=/usr/bin:/bin\nshell="bash --posix"\n'
    if bu:
        mounts += ['-v', f'{Path(bu).resolve()}:/bu:ro', '--tmpfs', '/ours:exec,mode=1777']
        script = OURS + '\nshell=/ours/psh\n'
    script += 'export PATH\ncd /tmp\n'
    script += 'exec sh /faults.sh $shell\n' if faults else 'exec $shell "/demos/$0" "$@"\n'
    done = subprocess.run(
        ['docker', 'run', '--rm', '--init', '--network', 'none', '--user', '1000:1000',
         '--env', 'TZ=UTC', *mounts, image, 'sh', '-c', script, *argv],
        stdin=subprocess.DEVNULL, capture_output=True, timeout=300)
    return {'out': done.stdout, 'err': done.stderr, 'status': b'%d\n' % done.returncode}


def main():
    image, choice = sys.argv[1:]
    cases = json.loads((HERE / 'suite/manifest.json').read_text())['cases']
    failed = 0
    for label, bu in [('reference', None)] + ([] if choice == '--write' else [('ours', choice)]):
        with ThreadPoolExecutor(4) as pool:
            results = list(pool.map(lambda case: run(image, case['argv'], bu), cases))
        for case, result in zip(cases, results):
            for kind, text in result.items():
                golden = HERE / 'suite/golden' / f"{case['id']}.{kind}"
                if choice == '--write':
                    golden.write_bytes(text)
                elif golden.read_bytes() != text:
                    failed += 1
                    print(f'{label} {case["id"]}.{kind} differs:\n{text.decode(errors="replace")}')
        print(f'{label}: ran {len(cases)} cases')
        if choice != '--write':
            faults = run(image, [], bu, faults=True)
            failed += faults['status'] != b'0\n'
            print(f'{label}: faults.sh exit {faults["status"].decode()}'
                  + (faults['out'] + faults['err']).decode(errors='replace'), end='')
    sys.exit(failed > 0)


if __name__ == '__main__':
    main()
