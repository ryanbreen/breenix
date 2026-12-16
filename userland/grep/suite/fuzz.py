"""Regenerate only the bounded inputs and pattern rows, never goldens."""
import json
import random
from pathlib import Path

root = Path(__file__).parent
rng = random.Random(416)


def case(name, argv, data):
    (root / "inputs" / (name + ".in")).write_text(data)
    print(json.dumps(dict(id=name, argv=argv, source="gnu")))


for flag,atoms in [('E',['(ab|c)','[ab]','a.','[0-9]']),('F',['.','ab','[a]','++']),('G',[r'a\+',r'\(b\|c\)','[ac]','b.']),('P',[r'\d','a(?=b)','[ac]+?',r'b\w'])]:
    for i,atom in enumerate(rng.sample(atoms,len(atoms))):
        pat=rng.choice(['','b','c'])+atom+rng.choice(['','a','1'])
        data=''.join(''.join(rng.choices('aabc12.+[] ',k=rng.randrange(1,65)))+'\n' for _ in range(12))
        case(f'fuzz-416-{flag.lower()}{i}',['-'+flag+'no',pat],data)
