from subprocess import check_output
from sys import argv

for text, pattern, suffix in [
    ("/usr/lib/foo.so", r".*/\(.*\)", b"foo.so"),
    ("foo.tar.gz", r".*\.\(.*\)", b"gz"),
    ("a=b=c", r".*=\(.*\)", b"c"),
]:
    assert check_output([argv[1], text, ":", pattern]) == suffix + b"\n"
