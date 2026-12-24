#!/bin/sh
# workspace.sh TREE WORKSPACE VIEW: a view of the source tree whose top is one workspace,
# userland or userspace/commands.
# Cargo hashes absolute paths for dependencies outside the workspace, even
# with rustc path remapping. Give both twins the same relative package paths.
# The caller owns a fresh directory and keeps it alive until Cargo finishes.
set -eu
tree=$1
workspace=$2
view=$3
ln -s "$tree/libs" "$view/libs"
for top in userland userspace/commands; do
    mkdir -p "$view/$top"
    # One process makes the hundreds of links.
    ln -s "$tree/$top"/* "$view/$top/"
    rm -f "$view/$top/target"
    # The other workspace keeps its manifest, which its packages inherit from.
    [ "$top" = "$workspace" ] || continue
    for link in "$view/$top"/*; do
        [ -d "$link" ] || rm -f "$link"
    done
done
cp "$tree/$workspace/Cargo.lock" "$view/Cargo.lock"
# Only the workspace root moves. Keep the original package manifests,
# dependency edges, profiles, and lock file. Shared dependency paths are
# relative to this new root, where libs is.
awk -F '"' -v workspace="$workspace" '
    BEGIN { OFS = FS }
    /^\[/ { shared = ($0 == "[workspace.dependencies]") }
    shared && /path[[:space:]]*=/ {
        for (i = 2; i <= NF; i += 2)
            if ($(i - 1) ~ /path[[:space:]]*=[[:space:]]*$/) sub(/^(\.\.\/)+libs\//, "libs/", $i)
    }
    /^members[[:space:]]*=/ { print "exclude = [\"libs\", \"userland\", \"userspace\"]"; members = 1 }
    members {
        for (i = 2; i <= NF; i += 2) $i = workspace "/" $i
        if (/\]/) members = 0
    }
    { print }
' "$tree/$workspace/Cargo.toml" > "$view/Cargo.toml"
