#!/bin/bash
# Create ext2 disk image for Breenix kernel testing
#
# This script creates an ext2 filesystem image (payload-sized, at least 256MB) with:
#   - Test files for filesystem testing
#   - psh as /bin/sh and /bin/ash, and the commands of userland/ and userspace/commands/
#   - hello_world binary for exec testing
#   - Test binaries in /usr/libexec/breenix
#
# Requires Docker on macOS (or mke2fs on Linux).
#
# Usage:
#   ./scripts/create_ext2_disk.sh
#   ./scripts/create_ext2_disk.sh --arch aarch64
#   ./scripts/create_ext2_disk.sh --arch aarch64 --size 128
#   ./scripts/create_ext2_disk.sh --stage-from SEED --output WORK_IMAGE --suite ID[,ID...]
#       [--arch aarch64] [--toolchain-bundle BUNDLE] [--milestone EFFORT/ID]
#   BREENIX_EXT2_OWNERS=FILE ./scripts/create_ext2_disk.sh --root DIR --programs DIR [--arch aarch64]
#
# --root puts the files of an ordinary image in a new directory and makes no image. The programs
# are what `userspace/programs/build.sh --stage` left. FILE lists the owners, which scripts/install-layout.sh
# cannot set. `bdev sync-userland` compares a running machine with the result.
#
# Suite staging makes a separate work image from the ordinary seed and
# reserves target/ext2*.img and testdata/ext2.img for the seed builder.
#
# --size below what the current userspace binaries + fonts payload needs is
# rejected up front with the computed shortfall (#850) rather than failing
# partway through the copy step with ENOSPC -- omit --size to get the
# payload-derived default, with a 256MB floor on both architectures.
#
# Or use xtask:
#   cargo run -p xtask -- create-ext2-disk

set -e
# Modes in the image come from the layout table and this script, not from the
# caller: vm-persistent.sh runs under umask 077, which left /etc/breenix 0700 and
# /etc/hosts 0600 on persistent installs, unreadable to the operator.
umask 022

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
TARGET_DIR="$PROJECT_ROOT/target"
SIZE_MB=256
SIZE_EXPLICIT=0

ARCH="x86_64"
STAGE_FROM=
STAGE_OUTPUT=
STAGE_SUITE=
TOOLCHAIN_BUNDLE=
STAGE_MILESTONE=
ROOT_DIR=
PROGRAMS=
while [[ $# -gt 0 ]]; do
    [ "$#" -ge 2 ] || { echo "$1 needs a value" >&2; exit 2; }
    case "$1" in
        --stage-from) STAGE_FROM="$2"; shift 2 ;;
        --output) STAGE_OUTPUT="$2"; shift 2 ;;
        --suite) STAGE_SUITE="$2"; shift 2 ;;
        --toolchain-bundle) TOOLCHAIN_BUNDLE="$2"; shift 2 ;;
        --milestone) STAGE_MILESTONE="$2"; shift 2 ;;
        --root) ROOT_DIR="$2"; shift 2 ;;
        --programs) PROGRAMS="$2"; shift 2 ;;
        --arch)
            ARCH="$2"
            shift 2
            ;;
        --size)
            SIZE_MB="$2"
            SIZE_EXPLICIT=1
            shift 2
            ;;
        *)
            echo "Usage: $0 [--arch x86_64|aarch64] [--size MB]" >&2
            echo "       $0 --stage-from SEED --output WORK_IMAGE --suite SUITES [--toolchain-bundle BUNDLE]" >&2
            echo "       BREENIX_EXT2_OWNERS=FILE $0 --root DIR --programs DIR [--arch x86_64|aarch64]" >&2
            exit 1
            ;;
    esac
done

if [ -n "$STAGE_FROM" ]; then
    [ -n "$STAGE_OUTPUT" ] && [ "$SIZE_EXPLICIT" -eq 0 ] || {
        echo "--stage-from needs --output and uses the seed's size" >&2
        exit 2
    }
    staging=()
    [ -z "$TOOLCHAIN_BUNDLE" ] || staging+=(--toolchain-bundle "$TOOLCHAIN_BUNDLE")
    [ -z "$STAGE_MILESTONE" ] || staging+=(--milestone "$STAGE_MILESTONE")
    exec python3 "$SCRIPT_DIR/toolchain-image.py" stage "$STAGE_FROM" "$STAGE_OUTPUT" \
        --arch "$ARCH" --suite "$STAGE_SUITE" ${staging[@]+"${staging[@]}"}
fi
[ -z "$STAGE_OUTPUT$STAGE_SUITE$TOOLCHAIN_BUNDLE$STAGE_MILESTONE" ] || {
    echo "suite staging options need --stage-from" >&2
    exit 2
}
if [ -n "$ROOT_DIR$PROGRAMS" ]; then
    [ -n "$ROOT_DIR" ] && [ -n "$PROGRAMS" ] && [ -n "${BREENIX_EXT2_OWNERS:-}" ] || {
        echo "--root needs --programs and BREENIX_EXT2_OWNERS" >&2
        exit 2
    }
    # The files go in place with this machine's tools, as for a reproducible image.
    BREENIX_REPRODUCIBLE_EXT2=1
fi

if [[ "$ARCH" == "aarch64" ]]; then
    USERSPACE_DIR="$PROJECT_ROOT/userspace/programs/aarch64"
    SEED_FILE="$TARGET_DIR/ext2-aarch64.img"
    # The ARM64 seed is published in target/ only. A copy in testdata/, which
    # earlier runs left, would enter the host checks that pack testdata/
    # (vfs-host-tests root_cost, #3624).
    TESTDATA_FILE=
    STALE_TESTDATA="$PROJECT_ROOT/testdata/ext2-aarch64.img"
    # ARM64 uses the same payload-derived default as x86_64
else
    USERSPACE_DIR="$PROJECT_ROOT/userspace/programs"
    SEED_FILE="$TARGET_DIR/ext2.img"
    # metal-build packs the x86-64 seed from testdata/.
    TESTDATA_FILE="$PROJECT_ROOT/testdata/ext2.img"
    STALE_TESTDATA=
fi
[ -z "$PROGRAMS" ] || USERSPACE_DIR="$PROGRAMS"
# Pack into a private file beside the seed. The seed is replaced, by a rename,
# only after the layout check, so a failed or interrupted pack leaves it as it was.
OUTPUT_FILE="$TARGET_DIR/.$(basename "$SEED_FILE").partial"

# Both native and gate disks use the exact output of the local libc build.
# The seed records the checked generation for suite staging (toolchain-image.py).
GENERATION_RECORD="$TARGET_DIR/userspace-generation-$ARCH.json"
mkdir -p "$TARGET_DIR"
if [ -z "$ROOT_DIR" ]; then
    rm -f "$GENERATION_RECORD"
    python3 "$PROJECT_ROOT/scripts/userspace-manifest.py" check --arch "$ARCH" --generation-record "$GENERATION_RECORD"
    rm -f "$OUTPUT_FILE"
    echo "Creating ext2 disk image..."
fi
echo "  Arch: $ARCH"
echo "  Output: ${ROOT_DIR:-$SEED_FILE}"

# The breengel suite's test data (docs/gui/breengel.md sections 8.6, 10, 11 and 13):
# testdata/breengel/ and the reviewed references under docs/suites/frames/breengel/ are
# installed at /usr/local/test/share/breengel/ and /usr/local/test/share/breengel/frames/.
BREENGEL_DATA="$PROJECT_ROOT/testdata/breengel"
BREENGEL_FRAMES="$PROJECT_ROOT/docs/suites/frames/breengel"
UITEST_FRAMES="$PROJECT_ROOT/docs/suites/frames/ui-testing"
# The order of text in each language, which sort, ls, and the shells read. An older
# Wonderland has none.
TEXT_ORDERS="$PROJECT_ROOT/userland/data/collation/orders"

# --- #850: refuse a --size too small for the real payload -----------------
#
# This script's copy step installs the *.elf files directly under
# $USERSPACE_DIR (top-level glob, matching the `for elf_file in .../*.elf`
# loops below) plus the *.ttf files under $PROJECT_ROOT/fonts, independent
# of --size. A requested size smaller than that payload used to fail
# partway through the Docker copy step with a bare "No space left on
# device" from `cp`, after the image had already been created and
# partially populated (#850). Compute the payload up front and fail
# loudly, before touching Docker/mke2fs at all, rather than truncating an
# image mid-copy.
file_size_bytes() {
    # Portable stat: BSD/macOS uses -f%z, GNU/Linux uses -c%s.
    stat -f%z "$1" 2>/dev/null || stat -c%s "$1"
}

# A directory has no size to fit, and counting takes seconds.
if [[ -z "$ROOT_DIR" ]]; then
payload_bytes=0
for f in "$USERSPACE_DIR"/*.elf "$PROJECT_ROOT/fonts"/*.ttf; do
    [[ -f "$f" ]] || continue
    payload_bytes=$(( payload_bytes + $(file_size_bytes "$f") ))
done

payload_bytes=$(( payload_bytes + $(file_size_bytes "$PROJECT_ROOT/docs/suites/frames/PROVENANCE.json") ))
for dir in "$BREENGEL_DATA" "$BREENGEL_FRAMES" "$UITEST_FRAMES"; do
    [[ -d "$dir" ]] || continue
    while IFS= read -r -d '' f; do
        payload_bytes=$(( payload_bytes + $(file_size_bytes "$f") ))
    done < <(find "$dir" -type f -print0)
done

# Headroom arithmetic (measured empirically against a real Docker mke2fs
# build of the actual aarch64 payload -- see planning/green-program/
# gates/ for the round that derived this):
#   - mke2fs/ext2 metadata (inode tables, block group descriptors, reserved
#     GDT blocks for future resize, block-size rounding per file) cost
#     ~30-40% of total image size at these sizes, not a fixed number of
#     bytes -- so the multiplier is applied to the payload, not added flat.
#   - +45% multiplier reproduced a comfortable ~15-20MB of genuine free
#     space left over on a 62MB real aarch64 payload (72MB requested left
#     only 0.8MB free -- too tight; 88-96MB requested left 14.7-21.8MB
#     free).
#   - +4MB flat on top covers /etc, /tmp, /home, /var/log and the small
#     built-in test text files each image also gets, which don't scale
#     with the binary/font payload above.
required_bytes=$(( payload_bytes * 29 / 20 + 4 * 1024 * 1024 ))
required_mb=$(( (required_bytes + 1024 * 1024 - 1) / (1024 * 1024) ))
payload_mb_display=$(( (payload_bytes + 1024 * 1024 - 1) / (1024 * 1024) ))

echo "  Payload: ${payload_mb_display}MB (userspace binaries + fonts)"
echo "  Minimum image size for this payload: ${required_mb}MB (incl. ext2 overhead + headroom)"

# An omitted size follows payload growth; an explicit request remains a limit.
if (( SIZE_EXPLICIT == 0 && required_mb > SIZE_MB )); then
    SIZE_MB=$required_mb
fi
echo "  Size: ${SIZE_MB}MB"

if (( SIZE_MB < required_mb )); then
    echo ""
    echo "ERROR: requested size ${SIZE_MB}MB is too small for the ${payload_mb_display}MB payload." >&2
    echo "  Needs at least ${required_mb}MB (shortfall: $((required_mb - SIZE_MB))MB)." >&2
    echo "  Refusing to build a disk image that would fail partway through the copy" >&2
    echo "  step with ENOSPC. Pass --size ${required_mb} or larger, or omit --size to" >&2
    echo "  use the payload-derived default." >&2
    exit 1
fi
fi

# Ensure target directory exists
mkdir -p "$TARGET_DIR"
mkdir -p "$PROJECT_ROOT/testdata"

# A test-only SSH key pair for the users suite's loopback logins and for test hosts:
# made for each image build (or taken from BREENIX_TEST_SSH_KEY_DIR, so two builds that
# must be byte-identical share one), authorized in this image only, for its test account
# sshtest and for root (whose login sshd refuses). It is not committed, and the
# persistent install leaves the key, the account and root's authorized keys behind.
TEST_SSH_DIR="${BREENIX_TEST_SSH_KEY_DIR:-}"
TEST_SSH_TEMP=
MAN_STAGE=
ZONES_STAGE=
LOCALES_STAGE=
LICENSES_STAGE=
CERTIFICATES_STAGE=
if [[ -z "$TEST_SSH_DIR" ]]; then
    TEST_SSH_DIR=$(mktemp -d "${TMPDIR:-/tmp}/breenix-test-ssh.XXXXXX")
    TEST_SSH_TEMP=$TEST_SSH_DIR
fi
remove_image_temps() {
    if [[ -n "$MAN_STAGE" ]]; then
        rm -rf "$MAN_STAGE"
    fi
    if [[ -n "$ZONES_STAGE" ]]; then
        rm -rf "$ZONES_STAGE"
    fi
    if [[ -n "$LOCALES_STAGE" ]]; then
        rm -rf "$LOCALES_STAGE"
    fi
    if [[ -n "$LICENSES_STAGE" ]]; then
        rm -rf "$LICENSES_STAGE"
    fi
    if [[ -n "$CERTIFICATES_STAGE" ]]; then
        rm -rf "$CERTIFICATES_STAGE"
    fi
    if [[ -n "$TEST_SSH_TEMP" ]]; then
        rm -rf "$TEST_SSH_TEMP"
    fi
}
trap remove_image_temps EXIT
LICENSES_STAGE=$(mktemp -d "$TARGET_DIR/licenses.XXXXXX")
python3 "$SCRIPT_DIR/licenses.py" "$LICENSES_STAGE"
MAN_STAGE=$(mktemp -d "$TARGET_DIR/man.XXXXXX")
python3 "$PROJECT_ROOT/userland/man/install.py" "$MAN_STAGE" "$PROJECT_ROOT/userspace/commands/man"
# Pages in mdoc, from which install.py takes no summary.
for name in bcrypt-pbkdf yescrypt-hash; do
    page="$PROJECT_ROOT/build/$name/$name.1"
    install -m 0644 "$page" "$MAN_STAGE/man1/" # The checkout's own mode can be private.
    sed -n "s/^\.Nd /$name	1	/p" "$page" >> "$MAN_STAGE/whatis"
done
LC_ALL=C sort -o "$MAN_STAGE/whatis" "$MAN_STAGE/whatis"
chmod 0644 "$MAN_STAGE/whatis" # sort gives its new file to the owner alone.
ZONES_STAGE=$(mktemp -d "$TARGET_DIR/zones.XXXXXX")
"$SCRIPT_DIR/time-zones.sh" "$ZONES_STAGE"
LOCALES_STAGE=$(mktemp -d "$TARGET_DIR/locales.XXXXXX")
"$SCRIPT_DIR/locales.sh" "$LOCALES_STAGE"
CERTIFICATES_STAGE=$(mktemp -d "$TARGET_DIR/certificates.XXXXXX")
python3 "$SCRIPT_DIR/ca-certificates.py" "$CERTIFICATES_STAGE"
if [[ ! -f "$TEST_SSH_DIR/id_ed25519" ]]; then
    if ! command -v ssh-keygen &> /dev/null; then
        echo "Error: ssh-keygen (OpenSSH) is required to make the image's test-only SSH key"
        exit 1
    fi
    ssh-keygen -q -t ed25519 -N '' -C breenix-test-image -f "$TEST_SSH_DIR/id_ed25519"
fi

# Check if we're on macOS or Linux
if [[ "$(uname)" == "Darwin" && "${BREENIX_REPRODUCIBLE_EXT2:-0}" != 1 ]]; then
    # macOS - use Docker
    if ! command -v docker &> /dev/null; then
        echo "Error: Docker is required on macOS to create ext2 images"
        echo "Install Docker Desktop: https://docs.docker.com/desktop/mac/install/"
        exit 1
    fi

    if ! docker info &> /dev/null; then
        echo "Error: Docker daemon is not running"
        echo "Start Docker Desktop and try again"
        exit 1
    fi

    echo "  Using Docker to create ext2 filesystem..."

    # Extract just the filename from OUTPUT_FILE for use in Docker
    OUTPUT_FILENAME=$(basename "$OUTPUT_FILE")

    BREENGEL_MOUNTS=()
    [[ -d "$BREENGEL_DATA" ]] && BREENGEL_MOUNTS+=(-v "$BREENGEL_DATA:/breengel-data:ro")
    [[ -d "$BREENGEL_FRAMES" ]] && BREENGEL_MOUNTS+=(-v "$BREENGEL_FRAMES:/breengel-frames:ro")
    ORDERS_MOUNT=()
    [[ ! -f "$TEXT_ORDERS" ]] || ORDERS_MOUNT=(-v "$TEXT_ORDERS:/text-orders:ro")

    docker run --rm --privileged \
        -v "$TARGET_DIR:/work" \
        -v "$USERSPACE_DIR:/binaries:ro" \
        -v "$PROJECT_ROOT/fonts:/fonts:ro" \
        -v "$PROJECT_ROOT/userspace/programs/share/applications/catalog:/applications-catalog:ro" \
        -v "$PROJECT_ROOT/userspace/programs/share/bcheck/catalog:/bcheck-catalog:ro" \
        -v "$PROJECT_ROOT/docs/suites/frames:/suite-frames:ro" \
        -v "$SCRIPT_DIR/install-ui-references.sh:/install-ui-references.sh:ro" \
        "${BREENGEL_MOUNTS[@]}" \
        "${ORDERS_MOUNT[@]}" \
        -v "$SCRIPT_DIR/install-layout.sh:/install-layout.sh:ro" \
        -v "$MAN_STAGE:/manuals:ro" \
        -v "$ZONES_STAGE:/zones:ro" \
        -v "$LOCALES_STAGE:/locales:ro" \
        -v "$LICENSES_STAGE:/licenses:ro" \
        -v "$CERTIFICATES_STAGE:/certificates:ro" \
        -v "$PROJECT_ROOT/userspace/programs/share/syslog.conf:/syslog.conf:ro" \
        -v "$PROJECT_ROOT/userspace/programs/share/etc:/etc-files:ro" \
        -v "$PROJECT_ROOT/userspace/programs/share/rust:/rust-commands:ro" \
        -v "$PROJECT_ROOT/userspace/commands/demos/scripts:/demos:ro" \
        -v "$PROJECT_ROOT/libs/libbreenix/src/layout.tsv:/layout.tsv:ro" \
        -v "$PROJECT_ROOT/libs/libbreenix/src/ssh/sshd_config:/ssh/sshd_config:ro" \
        -v "$PROJECT_ROOT/libs/libbreenix/src/service-tables:/service-tables:ro" \
        -v "$PROJECT_ROOT/libs/libbreenix/src/sysctl.d:/sysctl.d:ro" \
        -v "$GENERATION_RECORD:/generation-record:ro" \
        -v "$TEST_SSH_DIR:/test-ssh:ro" \
        -e "OUTPUT_FILENAME=$OUTPUT_FILENAME" \
        -e "BREENIX_WAIT_STRESS=${BREENIX_WAIT_STRESS:-0}" \
        -e "BREENIX_ARCH=$ARCH" \
        alpine:latest \
        sh -c '
            set -e
            apk add --no-cache e2fsprogs >/dev/null 2>&1

            # Create the empty disk image
            dd if=/dev/zero of=/work/$OUTPUT_FILENAME bs=1M count='"$SIZE_MB"' status=none

            # Create ext2 filesystem
            mke2fs -t ext2 -F /work/$OUTPUT_FILENAME >/dev/null 2>&1

            # Mount and populate
            mkdir -p /mnt/ext2
            mount /work/$OUTPUT_FILENAME /mnt/ext2

            # Create /bin, /sbin, /usr/libexec/breenix, and /usr/local/cbin directories
            mkdir -p /mnt/ext2/bin
            mkdir -p /mnt/ext2/sbin
            mkdir -p /mnt/ext2/usr/libexec/breenix
            mkdir -p /mnt/ext2/usr/bin

            # Create /etc with passwd and group for libc getpwuid/getgrgid
            mkdir -p /mnt/ext2/etc
            printf "127.0.0.1 localhost\n127.0.1.1 breenix\n::1 localhost\n" > /mnt/ext2/etc/hosts
            # The name servers and search domains of DHCP and of IPv6 routers, which init writes there.
            ln -s /run/resolv.conf /mnt/ext2/etc/resolv.conf
            printf "http 80/tcp www\nhttps 443/tcp\ndomain 53/tcp\ndomain 53/udp\nssh 22/tcp\n" > /mnt/ext2/etc/services
            printf "ip 0 IP\nicmp 1 ICMP\ntcp 6 TCP\nudp 17 UDP\nipv6 41 IPv6\nipv6-icmp 58 IPv6-ICMP\n" > /mnt/ext2/etc/protocols
            cat > /mnt/ext2/etc/passwd << PASSWD
root:x:0:0:root:/root:/bin/bsh
www-data:x:33:33:www-data:/var/www:/usr/sbin/nologin
nobody:x:65534:65534:nobody:/nonexistent:/bin/false
greeter:x:101:101:greeter:/nonexistent:/bin/nologin
sshtest:x:2000:2000:sshtest:/etc/breenix/test-ssh/home:/bin/sh
PASSWD
            cat > /mnt/ext2/etc/group << GROUP
root:x:0:
www-data:x:33:
nobody:x:65534:
greeter:x:101:
sshtest:x:2000:
GROUP

            # SSH: sshd generates the host key into /etc/ssh on its first start. The
            # test-only client key logs in as sshtest, whose home is beside the key (/home
            # is a separate disk), and is listed for root so that a test sees root refused.
            T=/mnt/ext2/etc/breenix/test-ssh
            mkdir -p /mnt/ext2/etc/ssh $T/home/.ssh /mnt/ext2/root/.ssh
            cp /test-ssh/id_ed25519 $T/id_ed25519
            cp /test-ssh/id_ed25519.pub $T/home/.ssh/authorized_keys
            cp /test-ssh/id_ed25519.pub /mnt/ext2/root/.ssh/authorized_keys
            chown -R 0:0 /mnt/ext2/etc/ssh $T /mnt/ext2/root
            chown -R 2000:2000 $T/home
            chmod 755 /mnt/ext2/etc/ssh $T
            chmod 700 $T/home $T/home/.ssh /mnt/ext2/root /mnt/ext2/root/.ssh
            chmod 600 $T/id_ed25519 $T/home/.ssh/authorized_keys /mnt/ext2/root/.ssh/authorized_keys

            # Create /etc/bshrc - startup config for the bsh ECMAScript shell
            cat > /mnt/ext2/etc/bshrc << 'BSHRC'
// Breenix Shell Configuration
// This file is evaluated as ECMAScript by bsh on startup.

// Global PATH - all standard binary directories
if (!env("PATH")) { env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin:/usr/local/bin"); }

// Home directory
if (!env("HOME")) { env("HOME", "/root"); }

// Shell identification
env("SHELL", "/bin/bsh");
BSHRC

            # The personal startup file useradd -m copies into a new home: an example only
            mkdir -p /mnt/ext2/etc/skel
            cat > /mnt/ext2/etc/skel/.bshrc << SKELRC
// ~/.bshrc: each interactive bsh runs this ECMAScript after /etc/bshrc.
// Remove the // below to list files with types, readable sizes and color.
// alias("ls", "ls -Fh --color=auto");
SKELRC
            chmod 644 /mnt/ext2/etc/skel/.bshrc

            # /tmp: owned by root, sticky and writable by other users (docs/users/design.md, section 4)
            mkdir -p /mnt/ext2/tmp
            chmod 1777 /mnt/ext2/tmp

            if [ "$BREENIX_ARCH" = "x86_64" ] && [ "${BREENIX_WAIT_STRESS:-0}" = "1" ]; then
                touch /mnt/ext2/etc/wait_stress.enabled
                echo "  Enabled wait_stress init gate"
            fi

            # Create /home for user data (Gus Kit saves, etc.)
            mkdir -p /mnt/ext2/home

            # Create /var/log for blogd kernel log persistence
            mkdir -p /mnt/ext2/var/log

            # Create test files for filesystem testing
            echo "Hello from ext2!" > /mnt/ext2/hello.txt
            echo "Truncate test file" > /mnt/ext2/trunctest.txt
            touch /mnt/ext2/empty.txt  # Empty file for wc testing
            mkdir -p /mnt/ext2/test
            echo "Nested file content" > /mnt/ext2/test/nested.txt
            # Dense shrink fixtures start allocated before the timed suite cases.
            fixture_block_size=$(stat -f -c %S /mnt/ext2)
            for fixture in files-io-large-shrink files-io-large-open; do
                dd if=/dev/zero bs="$fixture_block_size" count=129 status=none |
                    tr "\000" Z > "/mnt/ext2/test/$fixture"
            done
            # A directory whose entries span at least three blocks, for the
            # directories suite: hard links to one empty file under 200-byte
            # names, which ext2 stores in 208-byte records.
            mkdir -p /mnt/ext2/test/dir-blocks
            i=0
            while [ $((i * 208)) -le $((3 * fixture_block_size)) ]; do
                name=$(printf "%0200d" "$i")
                if [ "$i" -eq 0 ]; then
                    first=$name
                    touch "/mnt/ext2/test/dir-blocks/$first"
                else
                    ln "/mnt/ext2/test/dir-blocks/$first" "/mnt/ext2/test/dir-blocks/$name"
                fi
                i=$((i + 1))
            done
            printf "%s\n" "$i" > /mnt/ext2/test/dir-blocks-count

            # Create additional test content
            mkdir -p /mnt/ext2/deep/path/to/file
            echo "Deep nested content" > /mnt/ext2/deep/path/to/file/data.txt

            # Create multi-line test file for head/tail/wc testing (15 lines)
            cat > /mnt/ext2/lines.txt << EOF
Line 1
Line 2
Line 3
Line 4
Line 5
Line 6
Line 7
Line 8
Line 9
Line 10
Line 11
Line 12
Line 13
Line 14
Line 15
EOF

            mkdir -p /mnt/ext2/usr/share/applications
            cp /applications-catalog /mnt/ext2/usr/share/applications/catalog
            mkdir -p /mnt/ext2/usr/share/bcheck
            cp /bcheck-catalog /mnt/ext2/usr/share/bcheck/catalog

            # Install TrueType fonts
            mkdir -p /mnt/ext2/usr/share/fonts
            font_count=0
            for font_file in /fonts/*.ttf; do
                if [ -f "$font_file" ]; then
                    cp "$font_file" /mnt/ext2/usr/share/fonts/
                    font_count=$((font_count + 1))
                fi
            done
            echo "  Installed $font_count fonts in /usr/share/fonts"

            if [ -f /text-orders ]; then
                mkdir -p /mnt/ext2/usr/share/wonderland
                install -m 0644 /text-orders /mnt/ext2/usr/share/wonderland/orders
            fi

            sh /install-ui-references.sh /suite-frames /mnt/ext2

            # Install the breengel suite test data and reviewed reference frames
            if [ -d /breengel-data ] || [ -d /breengel-frames ]; then
                mkdir -p /mnt/ext2/usr/local/test/share/breengel
                [ -d /breengel-data ] && cp -R /breengel-data/. /mnt/ext2/usr/local/test/share/breengel/
                if [ -d /breengel-frames ]; then
                    mkdir -p /mnt/ext2/usr/local/test/share/breengel/frames
                    cp -R /breengel-frames/. /mnt/ext2/usr/local/test/share/breengel/frames/
                fi
                echo "  Installed $(find /mnt/ext2/usr/local/test/share/breengel -type f | wc -l) breengel test data files in /usr/local/test/share/breengel"
            fi

            # Create default system font configuration
            cat > /mnt/ext2/etc/fonts.conf << FONTSCONF
# Breenix System Font Configuration
# Apps read this file for default font settings.
# Use bfontpicker to change fonts interactively.
#
# Available fonts:
#   /usr/share/fonts/DejaVuSansMono.ttf
#   /usr/share/fonts/DejaVuSans.ttf
#   /usr/share/fonts/Inconsolata-Regular.ttf
#   /usr/share/fonts/JetBrainsMono-Regular.ttf
#
mono.font=/usr/share/fonts/DejaVuSansMono.ttf
mono.size=10
display.font=/usr/share/fonts/DejaVuSans.ttf
display.size=14
FONTSCONF
            echo "  Created /etc/fonts.conf"

            # Create /etc/hotkeys.conf - BWM hotkey configuration
            cat > /mnt/ext2/etc/hotkeys.conf << 'HOTKEYS'
# Breenix hotkey configuration
# Format: modifier+key = action
# Modifiers: Super (Cmd), Alt, Ctrl, Shift
# Actions: exec <path>, close, focus_next, focus_prev
# Double-tap: Super+Super = exec /usr/bin/blauncher

Super+Super  = exec /usr/bin/blauncher
Super+Return = exec /usr/bin/bterm
Super+,      = exec /usr/bin/bprefs
Alt+q        = close
Alt+Tab      = focus_next
Alt+Shift+Tab = focus_prev
HOTKEYS
            echo "  Created /etc/hotkeys.conf"

            # The locale of each session: login, su, sshd, and bdm read it.
            mkdir -p /mnt/ext2/etc/default
            echo "LANG=en_US.UTF-8" > /mnt/ext2/etc/default/locale

            # The time zone of the desktop and of logins without /etc/localtime (breengel::local_time): US Eastern.
            echo "EST5EDT,M3.2.0,M11.1.0" > /mnt/ext2/etc/desktop-zone

            # What a desktop session starts after bwm (bsession; the file
            # ~/.config/breenix/autostart in a home replaces it). This block
            # is a single-quoted sh -c argument: no apostrophes in it.
            cat > /mnt/ext2/etc/session-autostart << AUTOSTART
# Programs a desktop session starts after bwm, one per line.
/usr/bin/bterm
/usr/bin/bounce
AUTOSTART
            echo "  Created /etc/session-autostart"

            # Create /etc/init.js - bsh boot script executed by init
            if [ "$BREENIX_ARCH" = aarch64 ]; then
            cat > /mnt/ext2/etc/init.js << 'INITJS'
// Breenix boot script - executed by bsh on startup
// spawn() starts a process in the background and returns its PID.
// Keep launch non-blocking; timer sleeps during early single-CPU Parallels boot
// can delay the visible desktop behind background tasks.

// Window compositor (must start before GUI apps)
spawn("/usr/bin/bwm");

// GUI applications
spawn("/usr/bin/bterm");
spawn("/usr/bin/blog");
spawn("/usr/bin/bounce");
spawn("/usr/bin/bcheck");

// Log daemon starts after the visible desktop. On single-CPU Parallels, blogd
// initial /proc/kmsg drain can otherwise starve the boot script before GUI apps
// get scheduled.
spawn("/usr/sbin/blogd");
INITJS
            else
                echo "// The x86 boot script starts no network service: telnetd is not run on x86." > /mnt/ext2/etc/init.js
            fi
            echo "  Created /etc/init.js"

            # What syslogd writes where, syslog.conf(5).
            install -m 0644 /syslog.conf /mnt/ext2/etc/syslog.conf

            # What sh and bash read, the rotation of the logs, and rustc and cargo of the selected toolchain.
            cp -R /etc-files/. /mnt/ext2/etc/
            mkdir -p /mnt/ext2/usr/bin
            cp /rust-commands/* /mnt/ext2/usr/bin/

            # The service table init supervises (libs/libbreenix/src/services.rs).
            mkdir -p /mnt/ext2/etc/breenix
            cp "/service-tables/$BREENIX_ARCH" /mnt/ext2/etc/breenix/services
            chmod 0644 /mnt/ext2/etc/breenix/services
            echo "  Created /etc/breenix/services"
            mkdir -p /mnt/ext2/usr/lib/breenix
            cp /generation-record /mnt/ext2/usr/lib/breenix/userspace-generation.json
            chmod 0644 /mnt/ext2/usr/lib/breenix/userspace-generation.json
            echo "  Created /usr/lib/breenix/userspace-generation.json"

            sh /install-layout.sh /mnt/ext2 /binaries /layout.tsv
            cp -R /manuals/* /mnt/ext2/usr/share/man/
            mkdir -p /mnt/ext2/usr/share/doc
            cp -R /licenses/* /mnt/ext2/usr/share/doc/
            cp -R /zones/* /mnt/ext2/usr/share/zoneinfo/
            mkdir -p /mnt/ext2/usr/lib/locale
            cp -R /locales/* /mnt/ext2/usr/lib/locale/
            mkdir -p /mnt/ext2/usr/share/ca-certificates
            cp /certificates/* /mnt/ext2/usr/share/ca-certificates/
            cp /demos/* /mnt/ext2/usr/share/demos/
            # Image sysctl.d(5) defaults, which init applies at boot.
            install -m 0644 /sysctl.d/*.conf /mnt/ext2/usr/lib/sysctl.d/

            # Show what was created
            echo ""
            echo "ext2 filesystem contents:"
            echo "  Binaries in /bin:"
            ls -la /mnt/ext2/bin/ 2>/dev/null || echo "    (none)"
            echo "  Test binaries in /usr/libexec/breenix:"
            ls -la /mnt/ext2/usr/libexec/breenix/ 2>/dev/null || echo "    (none)"
            echo "  Test files:"
            find /mnt/ext2 -type f -not -path "/mnt/ext2/bin/*" -not -path "/mnt/ext2/usr/libexec/breenix/*" -exec ls -la {} \;

            # Unmount
            umount /mnt/ext2

            echo ""
            echo "ext2 image created successfully"
        '
else
    # Linux - use native tools
    if [[ -z "$ROOT_DIR" ]] && ! command -v mke2fs &> /dev/null; then
        echo "Error: mke2fs not found. Install e2fsprogs:"
        echo "  apt-get install e2fsprogs  # Debian/Ubuntu"
        echo "  yum install e2fsprogs      # RHEL/CentOS"
        exit 1
    fi

    # Create empty image
    if [[ -z "$ROOT_DIR" ]]; then
        dd if=/dev/zero of="$OUTPUT_FILE" bs=1M count=$SIZE_MB status=none
    fi

    # Mounted ext2 allocation depends on host process IDs. Gate cache builds
    # populate through libext2fs instead, giving clean builds identical placement.
    if [[ "${BREENIX_REPRODUCIBLE_EXT2:-0}" != 1 ]]; then
        mke2fs -t ext2 -F "$OUTPUT_FILE" >/dev/null 2>&1
    fi

    # Mount and populate (requires root)
    if [[ $EUID -ne 0 && "${BREENIX_REPRODUCIBLE_EXT2:-0}" != 1 ]]; then
        echo "Warning: Need root to mount and populate image"
        echo "Run with sudo or populate manually"
        exit 1
    fi

    if [[ -n "$ROOT_DIR" ]]; then
        mkdir -p "$ROOT_DIR"
        MOUNT_DIR=$(cd "$ROOT_DIR" && pwd)
    else
        MOUNT_DIR=$(mktemp -d)
    fi
    if [[ -z "$ROOT_DIR" && $EUID -ne 0 && "${BREENIX_REPRODUCIBLE_EXT2:-0}" == 1 ]]; then
        export BREENIX_EXT2_OWNERS="$MOUNT_DIR.owners"
        : > "$BREENIX_EXT2_OWNERS"
    fi
    MOUNTED=0
    cleanup_mount() {
        remove_image_temps
        if [[ "$MOUNTED" == 1 ]]; then
            umount "$MOUNT_DIR" || return
        fi
        rm -rf "$MOUNT_DIR"
        rm -f "${BREENIX_EXT2_OWNERS:-}"
    }
    [[ -n "$ROOT_DIR" ]] || trap cleanup_mount EXIT
    if [[ "${BREENIX_REPRODUCIBLE_EXT2:-0}" == 1 ]]; then
        chmod 755 "$MOUNT_DIR"
    else
        mount "$OUTPUT_FILE" "$MOUNT_DIR"
        MOUNTED=1
    fi

    # Create /bin, /sbin, /usr/libexec/breenix, and /usr/local/cbin directories
    mkdir -p "$MOUNT_DIR/bin"
    mkdir -p "$MOUNT_DIR/sbin"
    mkdir -p "$MOUNT_DIR/usr/libexec/breenix"
    mkdir -p "$MOUNT_DIR/usr/bin"

    # Create /etc with passwd and group for libc getpwuid/getgrgid
    mkdir -p "$MOUNT_DIR/etc"
    printf '127.0.0.1 localhost\n127.0.1.1 breenix\n::1 localhost\n' > "$MOUNT_DIR/etc/hosts"
    # The name servers and search domains of DHCP and of IPv6 routers.
    ln -s /run/resolv.conf "$MOUNT_DIR/etc/resolv.conf"
    printf 'http 80/tcp www\nhttps 443/tcp\ndomain 53/tcp\ndomain 53/udp\nssh 22/tcp\n' > "$MOUNT_DIR/etc/services"
    printf 'ip 0 IP\nicmp 1 ICMP\ntcp 6 TCP\nudp 17 UDP\nipv6 41 IPv6\nipv6-icmp 58 IPv6-ICMP\n' > "$MOUNT_DIR/etc/protocols"
    cat > "$MOUNT_DIR/etc/passwd" << PASSWD
root:x:0:0:root:/root:/bin/bsh
www-data:x:33:33:www-data:/var/www:/usr/sbin/nologin
nobody:x:65534:65534:nobody:/nonexistent:/bin/false
greeter:x:101:101:greeter:/nonexistent:/bin/nologin
sshtest:x:2000:2000:sshtest:/etc/breenix/test-ssh/home:/bin/sh
PASSWD
    cat > "$MOUNT_DIR/etc/group" << GROUP
root:x:0:
www-data:x:33:
nobody:x:65534:
greeter:x:101:
sshtest:x:2000:
GROUP

    # SSH: sshd generates the host key into /etc/ssh on its first start. The
    # test-only client key logs in as sshtest, whose home is beside the key (/home
    # is a separate disk), and is listed for root so that a test sees root refused.
    TEST_SSH_ROOT="$MOUNT_DIR/etc/breenix/test-ssh"
    mkdir -p "$MOUNT_DIR/etc/ssh" "$TEST_SSH_ROOT/home/.ssh" "$MOUNT_DIR/root/.ssh"
    cp "$TEST_SSH_DIR/id_ed25519" "$TEST_SSH_ROOT/id_ed25519"
    cp "$TEST_SSH_DIR/id_ed25519.pub" "$TEST_SSH_ROOT/home/.ssh/authorized_keys"
    cp "$TEST_SSH_DIR/id_ed25519.pub" "$MOUNT_DIR/root/.ssh/authorized_keys"
    if [[ $EUID -eq 0 ]]; then
        chown -R 0:0 "$MOUNT_DIR/etc/ssh" "$TEST_SSH_ROOT" "$MOUNT_DIR/root"
        chown -R 2000:2000 "$TEST_SSH_ROOT/home"
    else
        for path in "$TEST_SSH_ROOT/home" "$TEST_SSH_ROOT/home/.ssh" "$TEST_SSH_ROOT/home/.ssh/authorized_keys"; do
            printf '2000:2000\t%s\n' "$path" >> "$BREENIX_EXT2_OWNERS"
        done
    fi
    chmod 755 "$MOUNT_DIR/etc/ssh" "$TEST_SSH_ROOT"
    chmod 700 "$TEST_SSH_ROOT/home" "$TEST_SSH_ROOT/home/.ssh" "$MOUNT_DIR/root" "$MOUNT_DIR/root/.ssh"
    chmod 600 "$TEST_SSH_ROOT/id_ed25519" "$TEST_SSH_ROOT/home/.ssh/authorized_keys" "$MOUNT_DIR/root/.ssh/authorized_keys"

    # Create /etc/bshrc - startup config for the bsh ECMAScript shell
    cat > "$MOUNT_DIR/etc/bshrc" << 'BSHRC'
// Breenix Shell Configuration
// This file is evaluated as ECMAScript by bsh on startup.

// Global PATH - all standard binary directories
if (!env("PATH")) { env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin:/usr/local/bin"); }

// Home directory
if (!env("HOME")) { env("HOME", "/root"); }

// Shell identification
env("SHELL", "/bin/bsh");
BSHRC

    # The personal startup file useradd -m copies into a new home: an example only
    mkdir -p "$MOUNT_DIR/etc/skel"
    cat > "$MOUNT_DIR/etc/skel/.bshrc" << 'SKELRC'
// ~/.bshrc: each interactive bsh runs this ECMAScript after /etc/bshrc.
// Remove the // below to list files with types, readable sizes and color.
// alias("ls", "ls -Fh --color=auto");
SKELRC
    chmod 644 "$MOUNT_DIR/etc/skel/.bshrc"

    # /tmp: owned by root, sticky and writable by other users (docs/users/design.md, section 4)
    mkdir -p "$MOUNT_DIR/tmp"
    chmod 1777 "$MOUNT_DIR/tmp"

    if [ "$ARCH" = "x86_64" ] && [ "${BREENIX_WAIT_STRESS:-0}" = "1" ]; then
        touch "$MOUNT_DIR/etc/wait_stress.enabled"
        echo "  Enabled wait_stress init gate"
    fi

    # Create /home for user data (Gus Kit saves, etc.)
    mkdir -p "$MOUNT_DIR/home"

    # Create /var/log for blogd kernel log persistence
    mkdir -p "$MOUNT_DIR/var/log"

    # Create test files
    echo "Hello from ext2!" > "$MOUNT_DIR/hello.txt"
    echo "Truncate test file" > "$MOUNT_DIR/trunctest.txt"
    touch "$MOUNT_DIR/empty.txt"  # Empty file for wc testing
    mkdir -p "$MOUNT_DIR/test"
    echo "Nested file content" > "$MOUNT_DIR/test/nested.txt"
    # Match the dense fixtures installed by the Docker path above.
    if [[ "${BREENIX_REPRODUCIBLE_EXT2:-0}" == 1 ]]; then
        fixture_block_size="${BREENIX_EXT2_BLOCK_SIZE:-4096}"
    else
        fixture_block_size=$(stat -f -c %S "$MOUNT_DIR")
    fi
    for fixture in files-io-large-shrink files-io-large-open; do
        dd if=/dev/zero bs="$fixture_block_size" count=129 status=none |
            tr "\000" Z > "$MOUNT_DIR/test/$fixture"
    done
    # Match the multi-block directory installed by the Docker path above.
    mkdir -p "$MOUNT_DIR/test/dir-blocks"
    i=0
    while [ $((i * 208)) -le $((3 * fixture_block_size)) ]; do
        name=$(printf "%0200d" "$i")
        if [ "$i" -eq 0 ]; then
            first=$name
            touch "$MOUNT_DIR/test/dir-blocks/$first"
        else
            ln "$MOUNT_DIR/test/dir-blocks/$first" "$MOUNT_DIR/test/dir-blocks/$name"
        fi
        i=$((i + 1))
    done
    printf '%s\n' "$i" > "$MOUNT_DIR/test/dir-blocks-count"
    mkdir -p "$MOUNT_DIR/deep/path/to/file"
    echo "Deep nested content" > "$MOUNT_DIR/deep/path/to/file/data.txt"

    # Create multi-line test file for head/tail/wc testing (15 lines)
    cat > "$MOUNT_DIR/lines.txt" << EOF
Line 1
Line 2
Line 3
Line 4
Line 5
Line 6
Line 7
Line 8
Line 9
Line 10
Line 11
Line 12
Line 13
Line 14
Line 15
EOF

    # Install TrueType fonts
    mkdir -p "$MOUNT_DIR/usr/share/fonts"
    font_count=0
    for font_file in "$PROJECT_ROOT/fonts"/*.ttf; do
        if [ -f "$font_file" ]; then
            cp "$font_file" "$MOUNT_DIR/usr/share/fonts/"
            font_count=$((font_count + 1))
        fi
    done
    echo "  Installed $font_count fonts in /usr/share/fonts"

    sh "$PROJECT_ROOT/scripts/install-ui-references.sh" "$PROJECT_ROOT/docs/suites/frames" "$MOUNT_DIR"

    # Install the breengel suite test data and reviewed reference frames
    if [[ -d "$BREENGEL_DATA" || -d "$BREENGEL_FRAMES" ]]; then
        mkdir -p "$MOUNT_DIR/usr/local/test/share/breengel"
        [[ -d "$BREENGEL_DATA" ]] && cp -R "$BREENGEL_DATA/." "$MOUNT_DIR/usr/local/test/share/breengel/"
        if [[ -d "$BREENGEL_FRAMES" ]]; then
            mkdir -p "$MOUNT_DIR/usr/local/test/share/breengel/frames"
            cp -R "$BREENGEL_FRAMES/." "$MOUNT_DIR/usr/local/test/share/breengel/frames/"
        fi
        echo "  Installed $(find "$MOUNT_DIR/usr/local/test/share/breengel" -type f | wc -l) breengel test data files in /usr/local/test/share/breengel"
    fi

    mkdir -p "$MOUNT_DIR/usr/share/applications"
    cp "$PROJECT_ROOT/userspace/programs/share/applications/catalog" "$MOUNT_DIR/usr/share/applications/catalog"
    mkdir -p "$MOUNT_DIR/usr/share/bcheck"
    cp "$PROJECT_ROOT/userspace/programs/share/bcheck/catalog" "$MOUNT_DIR/usr/share/bcheck/catalog"
    if [ -f "$TEXT_ORDERS" ]; then
        mkdir -p "$MOUNT_DIR/usr/share/wonderland"
        install -m 0644 "$TEXT_ORDERS" "$MOUNT_DIR/usr/share/wonderland/orders"
    fi

    # Create default system font configuration
    cat > "$MOUNT_DIR/etc/fonts.conf" << FONTSCONF
# Breenix System Font Configuration
# Apps read this file for default font settings.
# Use bfontpicker to change fonts interactively.
#
# Available fonts:
#   /usr/share/fonts/DejaVuSansMono.ttf
#   /usr/share/fonts/DejaVuSans.ttf
#   /usr/share/fonts/Inconsolata-Regular.ttf
#   /usr/share/fonts/JetBrainsMono-Regular.ttf
#
mono.font=/usr/share/fonts/DejaVuSansMono.ttf
mono.size=10
display.font=/usr/share/fonts/DejaVuSans.ttf
display.size=14
FONTSCONF
    echo "  Created /etc/fonts.conf"

    # Create /etc/hotkeys.conf - BWM hotkey configuration
    cat > "$MOUNT_DIR/etc/hotkeys.conf" << 'HOTKEYS'
# Breenix hotkey configuration
# Format: modifier+key = action
# Modifiers: Super (Cmd), Alt, Ctrl, Shift
# Actions: exec <path>, close, focus_next, focus_prev
# Double-tap: Super+Super = exec /usr/bin/blauncher

Super+Super  = exec /usr/bin/blauncher
Super+Return = exec /usr/bin/bterm
Super+,      = exec /usr/bin/bprefs
Alt+q        = close
Alt+Tab      = focus_next
Alt+Shift+Tab = focus_prev
HOTKEYS
    echo "  Created /etc/hotkeys.conf"

    # The locale of each session: login, su, sshd, and bdm read it.
    mkdir -p "$MOUNT_DIR/etc/default"
    echo "LANG=en_US.UTF-8" > "$MOUNT_DIR/etc/default/locale"

    # The time zone of the desktop and of logins without /etc/localtime (breengel::local_time): US Eastern.
    echo "EST5EDT,M3.2.0,M11.1.0" > "$MOUNT_DIR/etc/desktop-zone"

    # What a desktop session starts after bwm (bsession; a user's
    # ~/.config/breenix/autostart replaces it).
    printf '# Programs a desktop session starts after bwm, one per line.\n/usr/bin/bterm\n/usr/bin/bounce\n' \
        > "$MOUNT_DIR/etc/session-autostart"
    echo "  Created /etc/session-autostart"

    # Create /etc/init.js - bsh boot script executed by init
    if [ "$ARCH" = aarch64 ]; then
    cat > "$MOUNT_DIR/etc/init.js" << 'INITJS'
// Breenix boot script - executed by bsh on startup
// spawn() starts a process in the background and returns its PID.
// Keep launch non-blocking; timer sleeps during early single-CPU Parallels boot
// can delay the visible desktop behind background tasks.

// Window compositor (must start before GUI apps)
spawn("/usr/bin/bwm");

// GUI applications
spawn("/usr/bin/bterm");
spawn("/usr/bin/blog");
spawn("/usr/bin/bounce");
spawn("/usr/bin/bcheck");

// Log daemon starts after the visible desktop. On single-CPU Parallels, blogd
// initial /proc/kmsg drain can otherwise starve the boot script before GUI apps
// get scheduled.
spawn("/usr/sbin/blogd");
INITJS
    else
        echo '// The x86 boot script starts no network service: telnetd is not run on x86.' > "$MOUNT_DIR/etc/init.js"
    fi
    echo "  Created /etc/init.js"

    # What syslogd writes where, syslog.conf(5).
    install -m 0644 "$PROJECT_ROOT/userspace/programs/share/syslog.conf" "$MOUNT_DIR/etc/syslog.conf"

    # What sh and bash read, the rotation of the logs, and rustc and cargo of the selected toolchain.
    cp -R "$PROJECT_ROOT/userspace/programs/share/etc/." "$MOUNT_DIR/etc/"
    mkdir -p "$MOUNT_DIR/usr/bin"
    cp "$PROJECT_ROOT"/userspace/programs/share/rust/* "$MOUNT_DIR/usr/bin/"

    # The service table init supervises (libs/libbreenix/src/services.rs).
    mkdir -p "$MOUNT_DIR/etc/breenix"
    cp "$PROJECT_ROOT/libs/libbreenix/src/service-tables/$ARCH" "$MOUNT_DIR/etc/breenix/services"
    chmod 0644 "$MOUNT_DIR/etc/breenix/services"
    echo "  Created /etc/breenix/services"
    mkdir -p "$MOUNT_DIR/usr/lib/breenix"
    if [[ -z "$ROOT_DIR" ]]; then
        cp "$GENERATION_RECORD" "$MOUNT_DIR/usr/lib/breenix/userspace-generation.json"
        chmod 0644 "$MOUNT_DIR/usr/lib/breenix/userspace-generation.json"
        echo "  Created /usr/lib/breenix/userspace-generation.json"
    fi

    sh "$SCRIPT_DIR/install-layout.sh" "$MOUNT_DIR" "$USERSPACE_DIR" "$PROJECT_ROOT/libs/libbreenix/src/layout.tsv"
    cp -R "$MAN_STAGE"/* "$MOUNT_DIR/usr/share/man/"
    mkdir -p "$MOUNT_DIR/usr/share/doc"
    cp -R "$LICENSES_STAGE"/* "$MOUNT_DIR/usr/share/doc/"
    cp -R "$ZONES_STAGE"/* "$MOUNT_DIR/usr/share/zoneinfo/"
    mkdir -p "$MOUNT_DIR/usr/lib/locale"
    cp -R "$LOCALES_STAGE"/* "$MOUNT_DIR/usr/lib/locale/"
    mkdir -p "$MOUNT_DIR/usr/share/ca-certificates"
    cp "$CERTIFICATES_STAGE"/* "$MOUNT_DIR/usr/share/ca-certificates/"
    cp "$PROJECT_ROOT"/userspace/commands/demos/scripts/* "$MOUNT_DIR/usr/share/demos/"
    # Image sysctl.d(5) defaults, which init applies at boot.
    install -m 0644 "$PROJECT_ROOT"/libs/libbreenix/src/sysctl.d/*.conf "$MOUNT_DIR/usr/lib/sysctl.d/"

    if [[ -n "$ROOT_DIR" ]]; then
        if [[ "$ARCH" == x86_64 && -n "${BREENIX_E6_DEVBOX:-}" ]]; then
            # An image gets it from scripts/devbox/toolchain.py, which adds no other file to /bin, /sbin, or /usr.
            install -m 0755 "$PROJECT_ROOT/userspace/commands/btest/bootstrap/bcargo" "$MOUNT_DIR/usr/bin/bcargo"
        fi
        exit 0
    fi

    # Show what was created
    echo ""
    echo "ext2 filesystem contents:"
    ls -la "$MOUNT_DIR/bin/"
    echo "  Test binaries in /usr/libexec/breenix:"
    ls -la "$MOUNT_DIR/usr/libexec/breenix/" 2>/dev/null || echo "    (none)"
    find "$MOUNT_DIR" -type f -not -path "$MOUNT_DIR/bin/*" -not -path "$MOUNT_DIR/usr/libexec/breenix/*" -exec ls -la {} +

    # Unmount and cleanup
    if [[ "${BREENIX_REPRODUCIBLE_EXT2:-0}" == 1 ]]; then
        E2FSPROGS_FAKE_TIME=946684800 mke2fs -t ext2 -b "${BREENIX_EXT2_BLOCK_SIZE:-4096}" -U 7fabead6-ba12-4c3b-835b-e076230994d9 -E hash_seed=00000000-0000-0000-0000-000000000000 -F -d "$MOUNT_DIR" "$OUTPUT_FILE" >/dev/null 2>&1
        if [[ $EUID -ne 0 ]]; then
            python3 "$SCRIPT_DIR/ext2-owners.py" "$OUTPUT_FILE" "$BREENIX_EXT2_OWNERS" "$MOUNT_DIR"
            rm -f "$BREENIX_EXT2_OWNERS"
            unset BREENIX_EXT2_OWNERS
        fi
        rm -rf "$MOUNT_DIR"
        trap remove_image_temps EXIT
    else
        umount "$MOUNT_DIR"
        MOUNTED=0
        rmdir "$MOUNT_DIR"
    fi

    echo "ext2 image created successfully"
fi

# Publish the seed, and the x86-64 copy in testdata/
if [[ -f "$OUTPUT_FILE" ]]; then
    if [[ "$ARCH" == x86_64 && -n "${BREENIX_E6_DEVBOX:-}" ]]; then
        # release checks both layout tables before publication.
        python3 "$SCRIPT_DIR/devbox/toolchain.py" release --version "$BREENIX_E6_DEVBOX" \
            --image "$OUTPUT_FILE" --dev-base
    else
        python3 "$SCRIPT_DIR/check-layout.py" "$OUTPUT_FILE" --table "$PROJECT_ROOT/libs/libbreenix/src/layout.tsv"
    fi
    mv -f "$OUTPUT_FILE" "$SEED_FILE"
    echo ""
    echo "ext2 disk created:"
    echo "  $SEED_FILE"
    if [[ -n "$STALE_TESTDATA" ]]; then
        # With the partial copy an interrupted earlier publisher left beside it.
        rm -f "$STALE_TESTDATA" "$(dirname "$STALE_TESTDATA")/.$(basename "$STALE_TESTDATA").partial"
    fi
    if [[ -n "$TESTDATA_FILE" ]]; then
        # metal-build packs from testdata/: copy beside it, then rename, so an
        # interrupted copy leaves the previous seed in place.
        TESTDATA_PARTIAL="$(dirname "$TESTDATA_FILE")/.$(basename "$TESTDATA_FILE").partial"
        rm -f "$TESTDATA_PARTIAL"
        cp "$SEED_FILE" "$TESTDATA_PARTIAL"
        mv -f "$TESTDATA_PARTIAL" "$TESTDATA_FILE"
        echo "  $TESTDATA_FILE"
    fi
    SIZE=$(ls -lh "$SEED_FILE" | awk '{print $5}')
    echo "  Size: $SIZE"
    echo ""
    echo "Contents:"
    echo "  /bin/{sh,ash} - links to /usr/bin/psh"
    echo "  /bin/*, /usr/bin/* - commands of userland/, userspace/commands/, and other programs"
    echo "  /usr/libexec/breenix/* - Test binaries (*_test, test_*)"
    echo "  /usr/sbin/telnetd - telnet daemon (disabled by default)"
    echo "  /etc/breenix/test-ssh/id_ed25519 - this image's test-only SSH key"
    echo "  /hello.txt - test file (1 line)"
    echo "  /lines.txt - multi-line test file (15 lines) for head/tail/wc"
    echo "  /test/nested.txt - nested test file"
    echo "  /deep/path/to/file/data.txt - deep nested test file"
else
    echo "Error: Failed to create ext2 image"
    exit 1
fi
