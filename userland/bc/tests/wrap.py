from subprocess import check_output
from sys import argv

wrapped = check_output([argv[1]], input=b"2^300\n")
assert b"\\\n" in wrapped
assert check_output([argv[1]], input=wrapped + b"1 + \\\n2\n") == wrapped + b"3\n"
