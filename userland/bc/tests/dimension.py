from subprocess import run
from sys import argv

program = b"a[69999]=7\na[16777215]=9\na[69999]+a[16777215]\na[16777216]=1\nlimits\n"
result = run([argv[1]], input=program, capture_output=True, check=True)
assert result.stdout.startswith(b"16\n")
assert b"BC_DIM_MAX      = 16777215\n" in result.stdout
assert result.stderr.count(b"Array subscript out of bounds") == 1
