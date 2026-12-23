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
        suite-transfer-fixture|suite-toolchain|suite-rust-host|suite-cxx-runtime) continue ;;
        userland-*) name=${name#userland-} ;;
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
# psh is the system shell. The links follow an update of that one file.
if [ -f "$binaries/psh.elf" ]; then
    for name in sh ash; do
        ln -s ../usr/bin/psh "$root/bin/$name"
    done
fi
# setarch takes the architecture from the name it is run as. Link the names it
# accepts: i386 and x86_64 only on x86-64, which is machine 62 in the ELF header.
if [ -f "$binaries/setarch.elf" ]; then
    for name in linux32 linux64 uname26; do
        ln -s setarch "$root/usr/bin/$name"
    done
    case $(od -An -tx1 -N20 "$binaries/setarch.elf" | tr -d ' \n') in
        *3e00)
            for name in i386 x86_64; do
                ln -s setarch "$root/usr/bin/$name"
            done
            ;;
    esac
fi
# Cargo package stems use hyphens. Keep the public dotted spellings
# attached to the individual binaries across atomic btest replacements.
for name in mkfs-minix fsck-minix mkfs-fat mkfs-vfat mkfs-ext2 fsck-ext2 mkfs-msdos fsck-fat fsck-vfat fsck-msdos; do
    if [ -f "$root/usr/sbin/$name" ]; then
        ln -s "$name" "$root/usr/sbin/${name%-*}.${name#*-}"
    fi
done
if [ -f "$root/usr/bin/cxxfilt" ]; then
    ln -s cxxfilt "$root/usr/bin/c++filt"
fi
if [ -f "$root/usr/sbin/mklost-found" ]; then
    ln -s mklost-found "$root/usr/sbin/mklost+found"
fi
# The multi-call binary picks a command from the name it is run as. Relative
# links follow an update of that one file. Hard links would not.
if [ -f "$binaries/bu.elf" ]; then
    set -f  # "[" is one of the names.
    while read -r kind directory target names; do
        [ "$kind" = links ] || continue
        for name in $names; do
            ln -s "$target" "$root/$directory/$name"
        done
    done < "$table"
    set +f
fi
# Preserve legacy callers across atomic replacements of the /bin programs.
if [ -f "$binaries/userland-sync.elf" ] || [ -f "$binaries/sync.elf" ]; then
    ln -s ../../bin/sync "$root/usr/bin/sync"
fi
if [ -f "$binaries/nologin.elf" ]; then
    ln -s ../../bin/nologin "$root/usr/sbin/nologin"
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
printf 'root:!:::::::\nnobody:*:::::::\ngreeter:*:::::::\nsshtest:!:::::::\n' > "$root/etc/shadow"
# The users suite's fixture accounts (docs/users/design.md, section 6): test images
# only, with locked passwords. Their homes sit beside the other test credentials in
# /etc/breenix, which the persistent install leaves behind with these lines.
for fixture in ua:2001 ub:2002 uw:2003 ud:2004; do
    name=${fixture%%:*}; id=${fixture#*:}
    printf '%s:x:%s:%s:Users suite fixture:/etc/breenix/test-users/%s:/bin/bsh\n' "$name" "$id" "$id" "$name" >> "$root/etc/passwd"
    printf '%s:x:%s:\n' "$name" "$id" >> "$root/etc/group"
    printf '%s:!:::::::\n' "$name" >> "$root/etc/shadow"
    mkdir -p "$root/etc/breenix/test-users/$name"
    set_owner "$id:$id" "$root/etc/breenix/test-users/$name"
    chmod 0700 "$root/etc/breenix/test-users/$name"
done
# What libbreenix writes when it migrates the earlier default policy. A test
# in userland/crates/bu-sudoers holds the two to the same text.
cat > "$root/etc/sudoers" <<'SUDOERS'
# The sudo policy, sudoers(5). Edit it with visudo(8), which checks it first.
Defaults env_reset
Defaults secure_path="/usr/sbin:/usr/bin:/sbin:/bin"
Defaults timestamp_timeout=5

# Of several rules that match, the last one decides.
root ALL=(ALL:ALL) ALL
%wheel ALL=(root) NOPASSWD: ALL

@includedir /etc/sudoers.d
SUDOERS
printf 'UMASK 022\nROOT_LOGIN no\nFAIL_DELAY 2\nLOGIN_RETRIES 1\n' > "$root/etc/login.defs"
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
        grep -E '^(sshtest|ua|ub|uw|ud|ug):' "$root/etc/$file" | sed "s/^/$file /"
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
