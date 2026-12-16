from subprocess import check_output
from sys import argv

word = b"a\xffb"
for args, result in [
    (["length", word], b"3"),
    ([word, "=", word], b"1"),
    ([word, "!=", b"a\xfeb"], b"1"),
    (["substr", word, "2", "1"], b"\xff"),
]:
    assert check_output([argv[1], *args]) == result + b"\n"
