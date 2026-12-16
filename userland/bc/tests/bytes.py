from subprocess import check_output
from sys import argv

assert check_output([argv[1]], input=b'# caf\xe9\n"\xff"\n5\n') == b"\xff5\n"
