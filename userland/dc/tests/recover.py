from subprocess import check_output
from sys import argv

for script, expected in [
    ("[a]1+f 5p", b"1\na\n5\n"),
    ("_1 v p", b"-1\n"),
    ("20i5p", b"5\n"),
    ("_1k 0o La p 5p", b"5\n"),
    ("5 _1:a 6p", b"6\n"),
    ("1 [a]=b 5p", b"5\n"),
]:
    assert check_output([argv[1], "-e", script]) == expected
assert check_output([argv[1], "-f", "missing-input.dc", "-e", "5p"]) == b"5\n"
