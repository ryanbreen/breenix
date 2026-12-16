from subprocess import check_output
from sys import argv

program = b"""if(0)
2
for(i=0;i<3;i++)
{
i
}
while(i>2)
--i
define f(x)
{
return(x+1)
}
f(2)
"""
assert check_output([argv[1]], input=program) == b"0\n1\n2\n2\n3\n"
