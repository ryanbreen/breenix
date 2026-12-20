#!/usr/bin/env python3
"""Run the demos' suite cases in the pinned Linux image and compare with the goldens.

    userland/demos/linux.py IMAGE BU        both command sets, against the goldens
    userland/demos/linux.py IMAGE --write   record the goldens from the reference tools

IMAGE is the one that tools/bcapture/linux.Dockerfile builds, with GNU patch added by
linux.Dockerfile here. BU is a static Linux
build of crates/bu. The first set is the image's own tools under bash --posix. The second
puts every command that BU has first on PATH and runs psh. The few demos commands that BU
links only on Breenix, such as ps, then still come from the image.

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


def run(image, case, bu=None):
    mounts = ['-v', f'{HERE / "scripts"}:/demos:ro']
    script = 'PATH=/usr/bin:/bin\nshell="bash --posix"\n'
    if bu:
        mounts += ['-v', f'{Path(bu).resolve()}:/bu:ro', '--tmpfs', '/ours:exec']
        script = OURS + '\nshell=/ours/psh\n'
    name, *args = case['argv']
    script += 'export PATH\ncd /tmp\nexec $shell "/demos/$0" "$@"\n'
    done = subprocess.run(
        ['docker', 'run', '--rm', '--init', '--network', 'none', '--env', 'TZ=UTC', *mounts,
         image, 'sh', '-c', script, name, *args],
        stdin=subprocess.DEVNULL, capture_output=True, timeout=120)
    return {'out': done.stdout, 'err': done.stderr, 'status': b'%d\n' % done.returncode}


def main():
    image, choice = sys.argv[1:]
    cases = json.loads((HERE / 'suite/manifest.json').read_text())['cases']
    failed = 0
    for label, bu in [('reference', None)] + ([] if choice == '--write' else [('ours', choice)]):
        with ThreadPoolExecutor(4) as pool:
            results = list(pool.map(lambda case: run(image, case, bu), cases))
        for case, result in zip(cases, results):
            for kind, text in result.items():
                golden = HERE / 'suite/golden' / f"{case['id']}.{kind}"
                if choice == '--write':
                    golden.write_bytes(text)
                elif golden.read_bytes() != text:
                    failed += 1
                    print(f'{label} {case["id"]}.{kind} differs:\n{text.decode(errors="replace")}')
        print(f'{label}: ran {len(cases)} cases')
    sys.exit(failed > 0)


if __name__ == '__main__':
    main()
