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
# What the system is, os-release(5).
cat > "$root/usr/lib/os-release" <<'RELEASE'
PRETTY_NAME="Breenix"
NAME="Breenix"
ID=breenix
HOME_URL="https://github.com/ryanbreen/breenix"
DOCUMENTATION_URL="https://github.com/ryanbreen/breenix/tree/main/docs"
BUG_REPORT_URL="https://github.com/ryanbreen/breenix/issues"
RELEASE
printf 'breenix\n' > "$root/etc/hostname"
# getty shows it above the login prompt: the system, its name, and the terminal.
printf 'Breenix \\n \\l\n\n' > "$root/etc/issue"
cat > "$root/etc/motd" <<'MOTD'
Welcome to Breenix. "man breenix" tells where things are, "man COMMAND" explains a command,
and "apropos WORD" finds one.
MOTD
cat > "$root/etc/fstab" <<'FSTAB'
# The file systems that mount(8) knows by name, fstab(5). The kernel mounts / and /home itself.
# <file system> <mount point> <type> <options> <dump> <pass>
FSTAB
mkdir -p "$root/etc/network" "$root/etc/cron.d" "$root/etc/nginx" "$root/var/www/html"
cat > "$root/etc/network/interfaces" <<'INTERFACES'
# The interfaces that ifup(8) sets up, interfaces(5). One that is not here keeps the address
# that the kernel's own DHCP client gives it.
auto lo
iface lo inet loopback
INTERFACES
# The history that sar(1) shows: a reading every ten minutes, and a report of each day.
cat > "$root/etc/cron.d/sysstat" <<'SYSSTAT'
PATH=/usr/sbin:/usr/bin:/sbin:/bin
@reboot root sa1 --boot
*/10 * * * * root sa1 1 1
7 0 * * * root sa2 -A
SYSSTAT
# teapot(8) with one site, /var/www/html. It starts when somebody starts it.
cat > "$root/etc/nginx/nginx.conf" <<'TEAPOT'
# The settings of teapot(8), described in teapot.conf(5).
user www-data;
worker_processes auto;
error_log /var/log/nginx/error.log;

events {
}

http {
    types {
        text/html html htm;
        text/css css;
        text/plain txt;
        text/xml xml;
        text/javascript js mjs;
        application/json json;
        application/pdf pdf;
        application/wasm wasm;
        image/gif gif;
        image/jpeg jpg jpeg;
        image/png png;
        image/svg+xml svg;
        image/webp webp;
        image/x-icon ico;
        font/woff2 woff2;
    }
    default_type application/octet-stream;
    access_log /var/log/nginx/access.log;
    sendfile on;

    include /etc/nginx/conf.d/*.conf;
    include /etc/nginx/sites-enabled/*;

    server {
        listen 80 default_server;
        listen [::]:80 default_server;
        root /var/www/html;
        index index.html;
    }
}
TEAPOT
cat > "$root/var/www/html/index.html" <<'PAGE'
<!DOCTYPE html>
<html lang="en">
<title>Breenix</title>
<h1>It works</h1>
<p>teapot serves this page from /var/www/html/index.html. Its settings are in /etc/nginx/nginx.conf.</p>
</html>
PAGE
chmod 0644 "$root/var/www/html/index.html"
# Without a UMASK a session's is 022, and sudo and su keep a stricter one of their caller, as on Debian.
printf 'HOME_MODE 0700\nROOT_LOGIN no\nFAIL_DELAY 2\nLOGIN_RETRIES 1\nCHFN_RESTRICT rwh\n' > "$root/etc/login.defs"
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
# The root certificates for TLS, where Debian has them. The file is in /usr, so that there is one copy, which a
# new image replaces. Without that image a machine has no /etc/ssl/certs, and curl goes by those built into it.
mkdir -p "$root/etc/ssl/certs"
chmod 0755 "$root/etc/ssl" "$root/etc/ssl/certs"
ln -s /usr/share/ca-certificates/ca-certificates.crt "$root/etc/ssl/certs/ca-certificates.crt"
# A machine that has none gets the same text from init, and from what brings it an sshd (etc_reconcile.rs).
cp "${table%/*}/ssh/sshd_config" "$root/etc/ssh/sshd_config"
# shells(5): every shell of the image, by each of its names.
for name in sh bash psh ash bsh; do
    for shell in "bin/$name" "usr/bin/$name"; do
        [ ! -e "$root/$shell" ] || printf '/%s\n' "$shell"
    done
done > "$root/etc/shells"
cat >> "$root/etc/group" <<'GROUPS'
adm:x:4:
tty:x:5:
mail:x:8:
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
        link) ln -s "$mode" "$root/$path"; continue ;;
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
# The service table is a factory default that reconciliation installs and updates.
if [ -f "$root/etc/breenix/services" ]; then
    mkdir "$root/usr/share/factory/etc/breenix"
    cp -p "$root/etc/breenix/services" "$root/usr/share/factory/etc/breenix/services"
fi
# Init clears both fixtures before the suite measures their absence.
for volatile in run tmp; do
    printf 'stale\n' > "$root/$volatile/layout-stale"
done
