#!/usr/bin/env python3
"""Accept every commit and print its full id.

The target policy is retired. Metal tools installed before that, and older branches, still read
this file from origin/main and need its answer; delete it once none of them is in use.
"""
import argparse
import subprocess
import sys

TARGETS = ('x86', 'parallels', 'vmware', 'arm64-qemu', 'x86-metal')

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--repo', required=True)
parser.add_argument('--commit', default='HEAD')
parser.add_argument('--target', choices=TARGETS, required=True)
parser.add_argument('--catchup', action='store_true')
args = parser.parse_args()
sys.exit(subprocess.call(['git', '-C', args.repo, 'rev-parse', '--verify', args.commit + '^{commit}']))
