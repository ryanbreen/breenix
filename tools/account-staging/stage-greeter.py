#!/usr/bin/env python3
"""Make a disposable ext2 root image whose live account files lack the greeter.

The copy keeps the greeter's rows in /usr/share/factory/etc, so the boot-time
reconciler must add them back. Init then prints
`[etc-reconcile] restored factory account rows: ...` on its console, and
scripts/suite-verdict.py requires that line from a password-groundwork boot.

usage: stage-greeter.py SOURCE.img OUTPUT.img

SOURCE is never written. OUTPUT must not exist. The edit runs e2fsprogs'
debugfs in an Alpine container, as scripts/create_ext2_disk.sh uses its mke2fs.
"""
import argparse
import shutil
import subprocess
import sys
from pathlib import Path

# Runs in the container with the output image at /work/root.img.
STAGE = r"""
set -eu
apk add --no-cache e2fsprogs-extra >/dev/null
img=/work/root.img
for spec in passwd:0100644 group:0100644 shadow:0100600; do
    name=${spec%%:*}; mode=${spec#*:}
    debugfs -R "cat /usr/share/factory/etc/$name" "$img" 2>/dev/null > /work/factory
    grep -q '^greeter:' /work/factory || { echo "factory $name has no greeter row" >&2; exit 3; }
    debugfs -R "cat /etc/$name" "$img" 2>/dev/null > /work/live
    grep -q '^greeter:' /work/live || { echo "live $name already lacks the greeter row" >&2; exit 3; }
    grep -v '^greeter:' /work/live > /work/staged || true
    debugfs -w -f - "$img" >/dev/null 2>&1 <<EOF
rm /etc/$name
write /work/staged /etc/$name
set_inode_field /etc/$name mode $mode
set_inode_field /etc/$name uid 0
set_inode_field /etc/$name gid 0
EOF
    debugfs -R "cat /etc/$name" "$img" 2>/dev/null > /work/check
    cmp -s /work/check /work/staged || { echo "/etc/$name did not take the staged bytes" >&2; exit 4; }
    if grep -q '^greeter:' /work/check; then echo "/etc/$name still has the greeter" >&2; exit 4; fi
    echo "staged /etc/$name: greeter removed, $(wc -l < /work/check) rows kept"
done
"""


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    if not args.source.is_file():
        parser.error(f"{args.source}: not a regular file")
    if args.output.exists():
        parser.error(f"{args.output}: exists; choose a new path")
    work = args.output.resolve().parent / f".{args.output.name}.stage"
    work.mkdir()
    try:
        image = work / "root.img"
        shutil.copyfile(args.source, image)
        result = subprocess.run(
            ["docker", "run", "--rm", "-v", f"{work}:/work", "alpine:latest", "sh", "-c", STAGE],
            check=False,
        )
        if result.returncode != 0:
            print(f"stage-greeter: staging failed with status {result.returncode}", file=sys.stderr)
            return 1
        image.rename(args.output)
    finally:
        shutil.rmtree(work)
    print(f"stage-greeter: wrote {args.output}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
