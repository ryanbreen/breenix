#!/bin/bash
#
# Git commit-msg hook: refuse a message that would close a GitHub issue by accident.
#
# GitHub closes an issue when a commit on main carries a close, fix, or resolve keyword directly in
# front of its number. It reads the bytes: a code fence or a "does not" makes no difference. Write a
# plain "#N", or put a word between the two.
#
# Nothing installs this. To use it, from the repository root:
#   ln -sf ../../scripts/hooks/commit-msg.sh .git/hooks/commit-msg
# or run it on a message file: scripts/hooks/commit-msg.sh <file>

set -euo pipefail

# Drop what git drops: the `commit -v` diff below its scissors line, and comment lines.
found="$(perl -0777 -ne '
    s/^#\s*-+\s*>8\s*-+\s*?\n.*//ms;
    s/^#(?!\d).*$//mg;
    print "  $1\n" while /\b((?:close[sd]?|fix(?:e[sd])?|resolve[sd]?)\s*:?\s+(?:[\w.-]+\/[\w.-]+#\d+|https?:\/\/github\.com\/[\w.-]+\/[\w.-]+\/(?:issues|pull)\/\d+|GH-\d+|#\d+))\b/gi;
' "$1")"
if [ -n "$found" ]; then
    printf 'commit-msg: this text closes an issue when it reaches main; separate the keyword from the number:\n%s\n' "$found" >&2
    exit 1
fi
