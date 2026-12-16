"""Run with the directory containing host builds of the text utilities."""
from pathlib import Path
import subprocess
import sys
import tempfile


def check(command, data, expected, status=0, diagnostic=b""):
    name, *args = command.split()
    result = subprocess.run([binary / name, *args], cwd=work, input=data, capture_output=True)
    if (result.returncode != status or result.stdout != expected
            or diagnostic not in result.stderr):
        failures.append(command)
        print(command, result.returncode, result.stdout[:60], result.stderr[:100])


binary = Path(sys.argv[1]).resolve()
failures = []
with tempfile.TemporaryDirectory() as directory:
    work = Path(directory)
    check("paste -d é - - -", b"1\n2\n3\n", "1é2é3\n".encode())
    check("paste -s -d €x", b"a\nb\nc\nd\n", "a€bxc€d\n".encode())
    check("cut -d: -f3 -s", b"a:b\nc:d:e\nx\n", b"\ne\n")
    check("cut -d: -f1,2 --complement -s", b"a:b\n", b"\n")
    left, right = work / "left", work / "right"
    left.write_bytes(b"a 1\nb 2\nd 4\nc 3\n")
    right.write_bytes(b"a x\nb y\nbb q\nd z\n")
    check("join left right", b"", b"a 1 x\nb 2 y\nd 4 z\n", 1, b"not sorted")

    (work / "dir").mkdir()
    right.write_bytes(b"x\n")
    for cmd in ("cut -f1", "expand", "unexpand", "fold", "rev", "tac", "paste -s"):
        check(cmd + " dir right", b"", b"x\n", 1, b"dir: Is a directory")
    check("nl dir right", b"", b"     1\tx\n", 1, b"dir: Is a directory")
    check("paste -s missing right", b"", b"x\n", 1, b"missing:")

    check("expand", b"caf\xe9\tx\n", b"caf\xe9    x\n")
    check("unexpand -a", b"caf\xe9    x\n", b"caf\xe9\tx\n")
    check("column -t", b"caf\xe9\tx\nnext\ty\n", b"caf\\xe9  x\nnext     y\n")

    left.write_bytes(b"k caf\xe9\n\xe8 left\n")
    right.write_bytes(b"k v\n\xe9 right\n")
    check("join left right", b"", b"k caf\xe9 v\n")

    left.write_bytes(b"abc 2\naBd 3\na_b 1\n")
    right.write_bytes(b"abd y\na_b x\n")
    check("join -i left right", b"", b"aBd 3 y\na_b 1 x\n")

    check("nl -fa -w1", b"a\n\\:\\:\nb\n\\:\nc\n", b"1\ta\n\n1\tb\n\n1\tc\n")

    check("unexpand -t4,8", b"a\tb\tc\td\n", b"a\tb\tc\td\n")

    check("fold -b -w2", b"a\xc3\xa9b\n", b"a\n\xc3\xa9\nb\n")
    check("fold -c -w10", b"ab\tcdef\tgh\n", b"ab\tcd\nef\tgh\n")

    spaces = b" " * 70000
    check("expand -t70000", b"\tx\n", spaces + b"x\n")
    check("unexpand -a -t100000", spaces + b"x\n", spaces + b"x\n")
    check("nl -w70000", b"a\n\n", spaces[1:] + b"1\ta\n" + spaces + b" \n")
    cell = b"x" * 70000
    check("column -t -s,", b"id,body,z\n1," + cell + b",q\n",
          b"id  body" + spaces[2:] + b"z\n1   " + cell + b"  q\n")

if failures:
    sys.exit(f"{len(failures)} failed")
