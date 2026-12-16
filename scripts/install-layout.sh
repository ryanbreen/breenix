#!/bin/sh
# Apply the single placement/ownership table to a populated image tree.
set -eu
root=$1
binaries=$2
table=$3
# An unprivileged image build records intended owners for debugfs to apply to
# the completed filesystem. Ordinary mounted/root builds still chown directly.
set_owner() {
    if [ -n "${BREENIX_EXT2_OWNERS:-}" ]; then
        printf '%s\t%s\n' "$1" "$2" >> "$BREENIX_EXT2_OWNERS"
    else
        chown "$1" "$2"
    fi
}
# Retire legacy fixture locations before the table creates directories and
# installs binaries that intentionally use those paths.
mkdir -p "$root/usr/libexec/breenix"
if [ -d "$root/usr/local/test/bin" ]; then
    # Includes the Rust-std non-UTF-8 hard link, which is a fixture rather than an ELF.
    for file in "$root/usr/local/test/bin"/*; do
        [ -e "$file" ] || continue
        mv "$file" "$root/usr/libexec/breenix/"
    done
    rmdir "$root/usr/local/test/bin"
fi
if [ -d "$root/usr/local/test/share" ]; then
    mv "$root/usr/local/test/share" "$root/usr/libexec/breenix/share"
fi
if [ -d "$root/usr/local/test" ]; then
    rmdir "$root/usr/local/test"
fi
while read -r kind path mode uid gid; do
    case "$kind" in
        dir) mkdir -p "$root/$path" ;;
    esac
done < "$table"
for elf in "$binaries"/*.elf; do
    [ -f "$elf" ] || continue
    name=${elf##*/}; name=${name%.elf}
    case "$name" in
        libc-busybox|suite-transfer-fixture|suite-toolchain|suite-rust-host|suite-cxx-runtime) continue ;;
        userland-cksum|userland-md5sum|userland-sha1sum|userland-sha224sum|userland-sha256sum|userland-sha384sum|userland-sha512sum|userland-b2sum|\
        userland-sort|userland-uniq|userland-tr|userland-shuf|userland-split|\
        userland-cut|userland-paste|userland-comm|userland-expand|userland-unexpand|userland-fold|userland-nl|userland-tac|userland-rev|\
        userland-mkdir|userland-rmdir|userland-rm|userland-ln|userland-cat|userland-head|userland-tail|userland-wc|userland-tee|userland-truncate|userland-mktemp|userland-readlink|userland-realpath|\
        userland-od|userland-hexdump|\
        userland-which|userland-cp|userland-mv|userland-install|userland-dd|userland-chmod|userland-chown|userland-chgrp|\
        userland-date|userland-df|userland-dir|userland-dircolors|userland-du|userland-ls|userland-stat|userland-touch|userland-tree|userland-vdir|\
        userland-basename|userland-dirname|userland-echo|userland-env|userland-printf|userland-sleep|userland-test|\
        userland-arch|userland-groups|userland-id|userland-link|userland-logname|userland-mkfifo|userland-mknod|userland-nproc|userland-sync|userland-tty|userland-uname|userland-unlink|userland-whoami)
            name=${name#userland-} ;;
    esac
    while read -r kind pattern destination mode gid; do
        [ "$kind" = bin ] || continue
        case "$name" in
            $pattern)
                # The old population step is retired below; copy straight from the ELF.
                rm -f "$root/bin/$name" "$root/sbin/$name" "$root/usr/local/test/bin/$name"
                cp "$elf" "$root/$destination/$name"
                set_owner "0:$gid" "$root/$destination/$name"
                chmod "$mode" "$root/$destination/$name"
                break ;;
        esac
    done < "$table"
done
# Cargo package names cannot spell "[". Point the public name at the
# thin binary so a subsequent btest install updates it atomically.
if [ -f "$binaries/bracket.elf" ]; then
    rm -f "$root/bin/["
    ln -s ../usr/libexec/breenix/bracket "$root/bin/["
fi
# Preserve legacy callers across atomic replacements of the /bin programs.
if [ -f "$binaries/userland-sync.elf" ]; then
    ln -s ../../bin/sync "$root/usr/bin/sync"
fi
for name in true false; do
    if [ -f "$binaries/$name.elf" ]; then
        ln -s "../bin/$name" "$root/sbin/$name"
    fi
done
for fixture in test deep; do
    if [ -d "$root/$fixture" ]; then
        rmdir "$root/usr/libexec/breenix/$fixture"
        mv "$root/$fixture" "$root/usr/libexec/breenix/$fixture"
    fi
done
if [ -d "$root/usr/local/libc" ]; then
    rmdir "$root/usr/libexec/breenix/libc/bin" "$root/usr/libexec/breenix/libc"
    mv "$root/usr/local/libc" "$root/usr/libexec/breenix/libc"
fi
if [ -f "$root/usr/libexec/breenix/rust-std-child_test" ]; then
    if [ -n "${BREENIX_EXT2_OWNERS:-}" ]; then
        # APFS refuses this byte in a host filename. Create the same fixture
        # directly in ext2 after packing, retaining its shared inode.
        printf 'link\t%s\t%s\377\n' "$root/usr/libexec/breenix/rust-std-child_test" \
            "$root/usr/libexec/breenix/rust-std-child_test" >> "$BREENIX_EXT2_OWNERS"
    else
        ln "$root/usr/libexec/breenix/rust-std-child_test" "$root/usr/libexec/breenix/rust-std-child_test$(printf '\377')"
    fi
fi
printf 'root:!:::::::\nnobody:*:::::::\nsshtest:!:::::::\n' > "$root/etc/shadow"
# The users suite's fixture accounts (docs/users/design.md, section 6): test images
# only, with locked passwords. Their homes sit beside the other test credentials in
# /etc/breenix, which the persistent install leaves behind with these lines.
for fixture in ua:2001 ub:2002 uw:2003; do
    name=${fixture%%:*}; id=${fixture#*:}
    printf '%s:x:%s:%s:Users suite fixture:/etc/breenix/test-users/%s:/bin/bsh\n' "$name" "$id" "$id" "$name" >> "$root/etc/passwd"
    printf '%s:x:%s:\n' "$name" "$id" >> "$root/etc/group"
    printf '%s:!:::::::\n' "$name" >> "$root/etc/shadow"
    mkdir -p "$root/etc/breenix/test-users/$name"
    set_owner "$id:$id" "$root/etc/breenix/test-users/$name"
    chmod 0700 "$root/etc/breenix/test-users/$name"
done
printf 'permit %%wheel as root nopass\n' > "$root/etc/sudo.policy"
printf 'UMASK 022\nROOT_LOGIN no\nFAIL_DELAY 2\n' > "$root/etc/login.defs"
printf '/bin/sh\n/bin/bsh\n' > "$root/etc/shells"
cat >> "$root/etc/group" <<'GROUPS'
adm:x:4:
tty:x:5:
wheel:x:10:uw
users:x:100:
ug:x:2100:ua
GROUPS
# The account records the test fixtures added, verbatim, and their memberships of
# system groups. persistent-install leaves out exactly these records, not an
# account matched by its name.
{
    for file in passwd group shadow; do
        grep -E '^(sshtest|ua|ub|uw|ug):' "$root/etc/$file" | sed "s/^/$file /"
    done
    printf 'member wheel uw\n'
} > "$root/etc/breenix/test-fixtures"
chmod 0644 "$root/etc/breenix/test-fixtures"
while read -r kind path mode uid gid; do
    case "$kind" in
        # Fixture migration replaces directories; apply metadata to the final inodes.
        dir) set_owner "$uid:$gid" "$root/$path"; chmod "$mode" "$root/$path" ;;
        file) [ -e "$root/$path" ] || : > "$root/$path"
              set_owner "$uid:$gid" "$root/$path"; chmod "$mode" "$root/$path" ;;
    esac
done < "$table"
# Defaults contain no generated test credentials or per-boot intent.
cp -a "$root/etc/." "$root/usr/share/factory/etc/"
rm -rf "$root/usr/share/factory/etc/breenix" "$root/usr/share/factory/etc/ssh"
mkdir "$root/usr/share/factory/etc/ssh"
# The service table is a factory default that reconciliation installs and updates.
if [ -f "$root/etc/breenix/services" ]; then
    mkdir "$root/usr/share/factory/etc/breenix"
    cp -p "$root/etc/breenix/services" "$root/usr/share/factory/etc/breenix/services"
fi
# Init clears both fixtures before the suite measures their absence.
for volatile in run tmp; do
    printf 'stale\n' > "$root/$volatile/layout-stale"
done
