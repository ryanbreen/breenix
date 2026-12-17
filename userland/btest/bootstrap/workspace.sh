#!/bin/sh
# Cargo hashes absolute paths for dependencies outside the workspace, even
# with rustc path remapping. Give both twins the same relative package paths.
# The caller owns a fresh directory and keeps it alive until Cargo finishes.
set -eu
src=$1
view=$2
mkdir "$view/userland"
ln -s "${src%/*}/libs" "$view/libs"
for dir in "$src"/*; do
    [ -d "$dir" ] || continue
    [ "${dir##*/}" != target ] || continue
    ln -s "$dir" "$view/userland/"
done
cp "$src/Cargo.lock" "$view/Cargo.lock"
# Only the workspace root moves. Keep the original package manifests,
# dependency edges, profiles, and lock file. Shared dependency paths are
# relative to this new root, where libs is a sibling of userland.
awk -F '"' '
    BEGIN { OFS = FS }
    /^\[/ { shared = ($0 == "[workspace.dependencies]") }
    shared && /path[[:space:]]*=/ {
        for (i = 2; i <= NF; i += 2)
            if ($(i - 1) ~ /path[[:space:]]*=[[:space:]]*$/ && $i ~ /^\.\.\/libs\//)
                $i = substr($i, 4)
    }
    /^members[[:space:]]*=/ { print "exclude = [\"libs\"]"; members = 1 }
    members {
        for (i = 2; i <= NF; i += 2) $i = "userland/" $i
        if (/\]/) members = 0
    }
    { print }
' "$src/Cargo.toml" > "$view/Cargo.toml"
