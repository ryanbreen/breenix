#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C
umask 022
tar -xpf /inputs/fixture.tar
for name in tree medium wide; do
    tar --sort=name -cf "$name.tar" "$name"
done
gzip -n -6 -c tree.tar > tree.tar.gz
xargs -0 sha256sum < /inputs/paths > checks
mapfile -d '' -t edits < /inputs/edits
for name in "${edits[@]}"; do
    printf '\nchanged\n' >> "$name"
done
mv tree tree.b
tar --sort=name --mtime=@1600000000 -cf tree.b.tar tree.b
tar -cf - tree.tar tree.b.tar tree.tar.gz medium.tar wide.tar checks
