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
        dir) printf '%s\0' "$root/$path" ;;
    esac
done < "$table" | xargs -0 mkdir -p
# The first row whose pattern matches a program places it. The rows are one case statement,
# because reading them again for each program took half a minute.
eval "place() {
    case \"\$1\" in
$(awk '$1 == "bin" { printf "%s) destination=%s mode=%s gid=%s ;;\n", $2, $3, $4, $5 }' "$table")
        *) return 1 ;;
    esac
}"
programs() {
    for elf in "$binaries"/*.elf; do
        [ -f "$elf" ] || continue
        name=${elf##*/}; name=${name%.elf}
        case "$name" in
            suite-transfer-fixture|suite-toolchain|suite-rust-host|suite-cxx-runtime) continue ;;
            userland-*) name=${name#userland-} ;;
        esac
        place "$name" || continue
        # The old population step is retired below; copy straight from the ELF.
        for old in "$root/bin/$name" "$root/sbin/$name"; do
            if [ -e "$old" ] || [ -L "$old" ]; then rm -f "$old"; fi
        done
        if [ -n "${BREENIX_EXT2_OWNERS:-}" ]; then
            set_owner "0:$gid" "$root/$destination/$name"
            printf '%s\0' -m "$mode" "$elf" "$root/$destination/$name"
        else
            printf '%s\0' "0:$gid" "$mode" "$elf" "$root/$destination/$name"
        fi
    done
}
if [ -n "${BREENIX_EXT2_OWNERS:-}" ]; then
    programs | xargs -0 -r -n 4 -P 6 install
else
    # The mode comes last, because chown clears a setuid bit.
    programs | xargs -0 -r -n 4 -P 6 sh -c 'cp "$3" "$4" && chown "$1" "$4" && chmod "$2" "$4"' sh
fi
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
# Scripts name bash by this path.
if [ -f "$binaries/bash.elf" ]; then
    ln -s ../usr/bin/bash "$root/bin/bash"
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
for name in mkfs-minix fsck-minix mkfs-fat mkfs-vfat mkfs-ext2 mkfs-ext3 mkfs-ext4 fsck-ext2 fsck-ext3 fsck-ext4 mkfs-msdos fsck-fat fsck-vfat fsck-msdos; do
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
# They are off PATH. The programs above stay the installed commands.
if [ -f "$binaries/bu.elf" ]; then
    # Read the names first: a pipeline does not fail when its first part does.
    names=$(cat "$binaries/bu-names.db")
    printf '%s\n' "$names" | while read -r name; do
        printf '%s\0' bu "$root/usr/libexec/breenix/bu/$name"
    done | xargs -0 -r -n 2 -P 6 ln -s
fi
# Preserve legacy callers across atomic replacements of the /bin programs.
if [ -f "$binaries/userland-sync.elf" ] || [ -f "$binaries/sync.elf" ]; then
    ln -s ../../bin/sync "$root/usr/bin/sync"
fi
if [ -f "$binaries/nologin.elf" ]; then
    ln -s ../../bin/nologin "$root/usr/sbin/nologin"
fi
# The service table of an installed system says /sbin/mount.
if [ -f "$binaries/mount.elf" ]; then
    ln -s ../usr/bin/mount "$root/sbin/mount"
fi
for name in true false; do
    if [ -f "$binaries/$name.elf" ]; then
        ln -s "../bin/$name" "$root/sbin/$name"
    fi
done
# Debian has these in /usr/sbin, and scripts name them there.
for name in accessdb accton adjtimex blkdiscard chcpu chmem chroot ctrlaltdel dump-acct dump-utmp \
    filefrag fsfreeze fstrim getty hwclock ipmaddr iptunnel kbdrate losetup mkswap nameif rdate \
    readprofile rtcwake runlevel sa swaplabel swapoff swapon sysctl; do
    [ ! -e "$root/usr/sbin/$name" ] || continue
    if [ -f "$root/usr/bin/$name" ]; then
        ln -s "../bin/$name" "$root/usr/sbin/$name"
    elif [ -f "$root/bin/$name" ]; then
        ln -s "../../bin/$name" "$root/usr/sbin/$name"
    fi
done
# On Debian /bin is /usr/bin, and /sbin is /usr/sbin, so a script names a command by either:
# #!/usr/bin/env, or /bin/perl. Link each name into the other directory of its pair.
link_names() {
    for file in "$root/$1"/*; do
        name=${file##*/}
        if [ -e "$file" ] && [ ! -e "$root/$2/$name" ] && [ ! -L "$root/$2/$name" ]; then
            printf '%s\0' "$3/$1/$name" "$root/$2/$name"
        fi
    done | xargs -0 -r -n 2 -P 6 ln -s
}
link_names bin usr/bin ../..
link_names usr/bin bin ..
link_names sbin usr/sbin ../..
link_names usr/sbin sbin ..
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
printf 'root:!:::::::\nwww-data:*:::::::\nnobody:*:::::::\ngreeter:*:::::::\nsshtest:!:::::::\n' > "$root/etc/shadow"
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
# in Wonderland's userland/crates/bu-sudoers holds the two to the same text.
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
printf 'UMASK 022\nHOME_MODE 0700\nROOT_LOGIN no\nFAIL_DELAY 2\nLOGIN_RETRIES 1\n' > "$root/etc/login.defs"
# nsswitch.conf(5): what this system's C library does. It knows the machine's own
# name, also one that hostname(1) or DHCP gave it, as nss-myhostname does.
cat > "$root/etc/nsswitch.conf" <<'SWITCH'
passwd:         files
group:          files
shadow:         files
gshadow:        files

hosts:          files myhostname dns
networks:       files

protocols:      files
services:       files
ethers:         files
rpc:            files
SWITCH
cat > "$root/etc/ssh/sshd_config" <<'SSHD'
# Public keys only, and never root: sshd allows passwords, and root with a key, unless this file says no.
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin no
SSHD
# shells(5): every shell of the image, by each of its names.
for name in sh bash psh ash bsh; do
    for shell in "bin/$name" "usr/bin/$name"; do
        [ ! -e "$root/$shell" ] || printf '/%s\n' "$shell"
    done
done > "$root/etc/shells"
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
        dir) ;;
        file) [ -e "$root/$path" ] || : > "$root/$path" ;;
        *) continue ;;
    esac
    set_owner "$uid:$gid" "$root/$path"
done < "$table"
while read -r kind path mode uid gid; do
    case "$kind" in
        dir|file) printf '%s\0' "$mode" "$root/$path" ;;
    esac
done < "$table" | xargs -0 -n 2 -P 6 chmod
# Defaults contain no generated test credentials or per-boot intent.
cp -a "$root/etc/." "$root/usr/share/factory/etc/"
rm -rf "$root/usr/share/factory/etc/breenix" "$root/usr/share/factory/etc/ssh"
mkdir "$root/usr/share/factory/etc/ssh"
# An installed machine that has no settings for sshd gets these at its next start (etc_reconcile.rs).
cp -p "$root/etc/ssh/sshd_config" "$root/usr/share/factory/etc/ssh/sshd_config"
# The service table is a factory default that reconciliation installs and updates.
if [ -f "$root/etc/breenix/services" ]; then
    mkdir "$root/usr/share/factory/etc/breenix"
    cp -p "$root/etc/breenix/services" "$root/usr/share/factory/etc/breenix/services"
fi
# Init clears both fixtures before the suite measures their absence.
for volatile in run tmp; do
    printf 'stale\n' > "$root/$volatile/layout-stale"
done
