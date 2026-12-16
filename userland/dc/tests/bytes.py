from subprocess import check_output
from sys import argv

assert check_output([argv[1]], input=b"#\xe9\n[\xff]p\n6p\n") == b"\xff\n6\n"
