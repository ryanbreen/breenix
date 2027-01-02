#!/usr/bin/env bash
# Build the Breenix Developer SDK for aarch64 and x86_64 from this checkout.
#
#   scripts/build-sdk.sh --prefix DIR [--fetch]
#
# DIR must not exist or be empty. The build is offline: --fetch (once per host) lets
# cargo and git reach the network so a cold cache is filled, and the next build needs
# none. The SDK is versioned by the commit it is built from, so the tree must be clean.
#
# The commit's sources are archived into a fixed build root, /tmp/breenix-sdk-build/<commit>,
# together with the pinned Rust library from BREENIX_RUST_FORK_LIBRARY (default:
# rust-fork/library), a git checkout holding the pin or a verified snapshot. A fixed root
# keeps cargo's path-derived crate hashes, and so the output, identical across checkouts.
# The stages in sdk/builder/stages/ then fill <root>/stage in order, the result is normalized
# and scanned for local paths, and it is moved to DIR.
#
# Host prerequisites: git, bash, python3 >= 3.9, rustup with the toolchain named by
# rust-toolchain.toml (components rust-src and llvm-tools). Nothing in a kernel build or
# a boot runs this script; only scripts/sdk-suite.py does.
set -euo pipefail

usage() {
    echo "usage: $0 --prefix DIR [--fetch]" >&2
    exit 2
}

PREFIX=
FETCH=0
while [ $# -gt 0 ]; do
    case "$1" in
        --prefix) [ $# -ge 2 ] || usage; PREFIX="$2"; shift 2 ;;
        --fetch) FETCH=1; shift ;;
        *) usage ;;
    esac
done
[ -n "$PREFIX" ] || usage

die() {
    echo "build-sdk: $*" >&2
    exit 1
}

CHECKOUT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
[ -z "$(git -C "$CHECKOUT" status --porcelain)" ] ||
    die "the checkout has uncommitted changes; the SDK is built from a commit"
COMMIT="$(git -C "$CHECKOUT" rev-parse HEAD)"
case "$PREFIX" in /*) ;; *) PREFIX="$PWD/$PREFIX" ;; esac
python3 "$CHECKOUT/scripts/userspace_generation.py" legacy "$CHECKOUT" "$PREFIX"
if [ -e "$PREFIX" ] && [ -n "$(ls -A "$PREFIX")" ]; then
    die "$PREFIX is not empty"
fi

FETCH_ARG=()
[ "$FETCH" = 0 ] || FETCH_ARG=(--fetch)
# The builder's home, which HOME need not name (the suite gives builds a home of their own).
REAL_HOME="$(python3 -c 'import os, pwd; print(pwd.getpwuid(os.getuid()).pw_dir)')"

# The fixed path preserves Cargo metadata hashes across users and checkouts.
# Refuse pre-created symlinks, foreign owners and directories others can alter.
BASE="$(python3 - <<'PYBASE'
import os, stat
base = '/tmp/breenix-sdk-build'
try:
    os.mkdir(base, 0o700)
except FileExistsError:
    pass
info = os.lstat(base)
if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid() or stat.S_IMODE(info.st_mode) & 0o022:
    raise SystemExit('build-sdk: unsafe build root ' + base)
print(base)
PYBASE
)"
LOCK="$BASE/$COMMIT.lock"
# One build of a commit at a time: re-run this script holding an exclusive lock on the
# commit's lock file (macOS has no flock(1)). The lock lives as long as the open file.
if [ "${BREENIX_SDK_BUILD_LOCK:-}" != "$LOCK" ]; then
    mkdir -p "$BASE"
    exec python3 -c '
import fcntl, os, sys
import stat
fd = os.open(sys.argv[1], os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600)
info = os.fstat(fd)
if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_nlink != 1:
    raise SystemExit("build-sdk: unsafe lock file")
fcntl.flock(fd, fcntl.LOCK_EX)
os.set_inheritable(fd, True)
os.environ["BREENIX_SDK_BUILD_LOCK"] = sys.argv[1]
os.execvp(sys.argv[2], sys.argv[2:])
' "$LOCK" bash "${BASH_SOURCE[0]}" --prefix "$PREFIX" "${FETCH_ARG[@]+"${FETCH_ARG[@]}"}"
fi

VERSION="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$CHECKOUT/sdk/sdk.toml")"
[ -n "$VERSION" ] || die "sdk/sdk.toml names no version"
SOURCE_DATE_EPOCH="$(git -C "$CHECKOUT" log -1 --format=%ct HEAD)"
export SOURCE_DATE_EPOCH LC_ALL=C TZ=UTC
umask 022

# The pinned toolchain, named explicitly: the build root holds no rust-toolchain.toml.
SDK_TOOLCHAIN="$(sed -n 's/^channel = "\(.*\)"$/\1/p' "$CHECKOUT/rust-toolchain.toml")"
[ -n "$SDK_TOOLCHAIN" ] || die "rust-toolchain.toml names no channel"
export RUSTUP_TOOLCHAIN="$SDK_TOOLCHAIN"
RUSTC_VV="$(rustc -vV)" || die "rustc for $SDK_TOOLCHAIN does not run (rustup toolchain install $SDK_TOOLCHAIN)"
HOST="$(printf '%s\n' "$RUSTC_VV" | sed -n 's/^host: //p')"
RUSTC_COMMIT="$(printf '%s\n' "$RUSTC_VV" | sed -n 's/^commit-hash: //p')"
RUST_SYSROOT="$(rustc --print sysroot)"
SDK_LLVM_TOOLS="$RUST_SYSROOT/lib/rustlib/$HOST/bin"
[ -x "$SDK_LLVM_TOOLS/llvm-nm" ] || die "$SDK_TOOLCHAIN has no llvm-tools (rustup component add llvm-tools --toolchain $SDK_TOOLCHAIN)"
[ -d "$RUST_SYSROOT/lib/rustlib/src/rust/library" ] ||
    die "$SDK_TOOLCHAIN has no rust-src (rustup component add rust-src --toolchain $SDK_TOOLCHAIN)"

# The pinned Rust library.
# The ordinary targets use the top-level pin, before [hosted] or any other table.
FORK_PIN="$(sed -n -e '/^[[:space:]]*\[/q' -e p "$CHECKOUT/rust-fork.toml")"
FORK_COMMIT="$(printf '%s\n' "$FORK_PIN" | sed -n 's/^commit = "\([0-9a-f]\{40\}\)"$/\1/p')"
[ -n "$FORK_COMMIT" ] || die "rust-fork.toml pins no full commit"
FORK_REPO="$(printf '%s\n' "$FORK_PIN" | sed -n 's/^repo = "\(.*\)"$/\1/p')"
# E6 std is the pin plus the repository's overlay (toolchain/targets/e6). The library is
# copied into the build root below and carries the overlay there; it may sit beside another
# checkout (sdk-suite builds a clean clone with the checkout's library).
FORK_LIBRARY="${BREENIX_RUST_FORK_LIBRARY:-$CHECKOUT/rust-fork/library}"
OVERLAY="$CHECKOUT/toolchain/targets/e6/std-thread-stack-min.patch"
python3 "$CHECKOUT/scripts/userspace_generation.py" legacy "$FORK_LIBRARY"
[ -d "$FORK_LIBRARY" ] || die "no pinned Rust library at $FORK_LIBRARY (set BREENIX_RUST_FORK_LIBRARY or run scripts/rust-fork.sh sync)"
FORK="$(cd "$FORK_LIBRARY/.." && pwd -P)"

ROOT_DIR="$BASE/$COMMIT"
rm -rf "$ROOT_DIR"
mkdir -p "$ROOT_DIR"
ROOT_REAL="$(cd "$ROOT_DIR" && pwd -P)"
if [ "${BREENIX_SDK_KEEP_BUILD:-0}" != 1 ]; then
    trap 'rm -rf "$ROOT_DIR"' EXIT
fi

echo "build-sdk: breenix-sdk $VERSION $COMMIT, toolchain $SDK_TOOLCHAIN, Rust library $FORK_COMMIT"

# The commit's sources the stages read.
SOURCES=""
for path in libs userspace/programs/linker.ld aarch64-breenix.json x86_64-breenix.json \
            x86_64-breenix-c.json rust-fork.toml rust-toolchain.toml sdk docs/sdk \
            scripts/libc-clean-archive.py scripts/libc-symbol-audit.py \
            scripts/libm_archive_guard.py scripts/breenix-cc; do
    if git -C "$CHECKOUT" cat-file -e "HEAD:$path" 2>/dev/null; then
        SOURCES="$SOURCES $path"
    fi
done
# shellcheck disable=SC2086
git -C "$CHECKOUT" archive --format=tar HEAD $SOURCES | tar -xf - -C "$ROOT_DIR"
# libs/gpu-abi has a link to these files of BreenGL, at the commit that breengel.toml names.
if [ -L "$CHECKOUT/breengel" ]; then
    python3 "$CHECKOUT/scripts/lanes.py" breengel >&2
    git -C "$CHECKOUT/build/breengel" archive --format=tar --prefix=breengel/ HEAD crates/stream/src | tar -xf - -C "$ROOT_DIR"
fi

# The pinned library goes to <root>/rust-fork/library, where its ../../libs/libc patch
# reaches this commit's libs/libc.
mkdir -p "$ROOT_DIR/rust-fork"
FORK_TEXTS="COPYRIGHT LICENSE-APACHE LICENSE-MIT"
if [ -f "$FORK/.rust-fork-snapshot.json" ]; then
    # A snapshot already carries the overlay (rust-fork.sh snapshot); it must be the current one.
    python3 - "$FORK" "$FORK_COMMIT" "$OVERLAY" <<'PY' || die "the Rust library snapshot at $FORK does not hold the pin and the current E6 overlay"
import hashlib, json, sys
from pathlib import Path
fork, pin, overlay = Path(sys.argv[1]), sys.argv[2], Path(sys.argv[3])
meta = json.loads((fork / '.rust-fork-snapshot.json').read_text())
digest = hashlib.sha256()
for path in sorted(fork.rglob('*')):
    if path.is_file() and path.name != '.rust-fork-snapshot.json':
        digest.update(str(path.relative_to(fork)).encode() + b'\0' + path.read_bytes() + b'\0')
sys.exit(0 if meta.get('commit') == pin and meta.get('digest') == digest.hexdigest()
         and meta.get('overlay') == hashlib.sha256(overlay.read_bytes()).hexdigest() else 1)
PY
    cp -R "$FORK/library" "$ROOT_DIR/rust-fork/library"
    for text in $FORK_TEXTS; do
        cp "$FORK/$text" "$ROOT_DIR/rust-fork/" ||
            die "the Rust library snapshot at $FORK lacks its license texts; take a new one (scripts/rust-fork.sh snapshot)"
    done
else
    if ! git -C "$FORK" cat-file -e "$FORK_COMMIT^{commit}" 2>/dev/null; then
        [ "$FETCH" = 1 ] || die "the Rust fork at $FORK lacks $FORK_COMMIT; run with --fetch once"
        git -C "$FORK" fetch --quiet --no-write-fetch-head "$FORK_REPO" "$FORK_COMMIT"
    fi
    # shellcheck disable=SC2086
    git -C "$FORK" archive --format=tar "$FORK_COMMIT" library $FORK_TEXTS | tar -xf - -C "$ROOT_DIR/rust-fork"
    git -C "$FORK" ls-tree -r "$FORK_COMMIT" library | while read -r mode kind sha path; do
        [ "$mode" = 160000 ] || continue
        git -C "$FORK/$path" cat-file -e "$sha^{commit}" 2>/dev/null ||
            die "the Rust fork's submodule $path lacks $sha; run scripts/rust-fork.sh sync"
        git -C "$FORK/$path" archive --format=tar --prefix="$path/" "$sha" | tar -xf - -C "$ROOT_DIR/rust-fork"
    done
    (cd "$ROOT_DIR/rust-fork/library" && git apply --no-index "$OVERLAY") ||
        die "the E6 std overlay does not apply to the Rust library at $FORK_COMMIT"
fi

SDK_STAGE="$ROOT_DIR/stage"
mkdir -p "$SDK_STAGE"

if [ "$FETCH" = 1 ]; then
    CARGO_NET_OFFLINE=false
else
    CARGO_NET_OFFLINE=true
fi
export CARGO_NET_OFFLINE

# The builder's own cargo, rustc and C compiler settings would change the SDK's bytes, or
# move artifacts away from where the stages look, without changing the commit it names: a
# CARGO_PROFILE_* variable, a [build] target-dir or [profile] in a config.toml, RUSTFLAGS,
# a rustc wrapper, CFLAGS for a build script. The stages get none of them. Every CARGO_*
# variable but the network switch and the job count is dropped, with rustc's and the C
# compiler's, and cargo gets a home of its own inside the build root, without a
# config.toml, that shares only the builder's download caches and their locks.
REAL_CARGO_HOME="${CARGO_HOME:-$REAL_HOME/.cargo}"
for name in $(compgen -e); do
    case "$name" in
        CARGO_NET_OFFLINE|CARGO_BUILD_JOBS) ;;
        CARGO_*|RUSTFLAGS|RUSTDOCFLAGS|RUSTC|RUSTDOC|RUSTC_WRAPPER|RUSTC_WORKSPACE_WRAPPER) unset "$name" ;;
        CC|CXX|AR|RANLIB|CFLAGS|CXXFLAGS|CPPFLAGS|LDFLAGS|ARFLAGS|CRATE_CC_NO_DEFAULTS) unset "$name" ;;
        CC_*|CXX_*|AR_*|CFLAGS_*|CXXFLAGS_*|ARFLAGS_*|TARGET_*|HOST_*) unset "$name" ;;
        CPATH|C_INCLUDE_PATH|CPLUS_INCLUDE_PATH|OBJC_INCLUDE_PATH|OBJCPLUS_INCLUDE_PATH|LIBRARY_PATH|COMPILER_PATH) unset "$name" ;;
        BREENIX_USERSPACE_REMAP) unset "$name" ;;
    esac
done
CARGO_HOME="$ROOT_DIR/.cargo-home"
mkdir -p "$REAL_CARGO_HOME/registry/index" "$REAL_CARGO_HOME/registry/cache" "$REAL_CARGO_HOME/git/db"
# The directory a crate's sources are unpacked in reaches the hash of every crate built from
# them, through its remap and rustc's working directory, even where no path shows in the
# output. So the registry's and git's sources are unpacked inside the fixed build root, where
# every builder has them at the same path, from the builder's download caches (the index,
# the .crate files and git databases), which are linked by their physical directories.
CACHE_REGISTRY="$(cd "$REAL_CARGO_HOME/registry" && pwd -P)"
CACHE_GIT="$(cd "$REAL_CARGO_HOME/git" && pwd -P)"
mkdir -p "$CARGO_HOME/registry/src" "$CARGO_HOME/git/checkouts"
ln -s "$CACHE_REGISTRY/index" "$CARGO_HOME/registry/index"
ln -s "$CACHE_REGISTRY/cache" "$CARGO_HOME/registry/cache"
ln -s "$CACHE_GIT/db" "$CARGO_HOME/git/db"
CARGO_REGISTRY="$ROOT_REAL/.cargo-home/registry"
CARGO_GIT="$ROOT_REAL/.cargo-home/git"
for entry in .package-cache .package-cache-mutate .global-cache; do
    [ -e "$REAL_CARGO_HOME/$entry" ] || : > "$REAL_CARGO_HOME/$entry"
    ln -s "$REAL_CARGO_HOME/$entry" "$CARGO_HOME/$entry"
done
export CARGO_HOME
# cargo also reads .cargo/config.toml from every directory above the one it runs in; the
# build root's own come from the commit, and none may sit above it.
for dir in "$(dirname "$ROOT_DIR")" "$(dirname "$ROOT_REAL")"; do
    while :; do
        for config in "$dir/.cargo/config" "$dir/.cargo/config.toml"; do
            [ ! -e "$config" ] || die "$config would configure the build's cargo; move it away"
        done
        [ "$dir" != / ] || break
        dir="$(dirname "$dir")"
    done
done

export SDK_ROOT="$ROOT_DIR" SDK_ROOT_REAL="$ROOT_REAL" SDK_STAGE SDK_COMMIT="$COMMIT" SDK_VERSION="$VERSION" \
    SDK_TOOLCHAIN SDK_LLVM_TOOLS SDK_RUSTC_COMMIT="$RUSTC_COMMIT" SDK_RUST_SYSROOT="$RUST_SYSROOT" \
    SDK_FORK_COMMIT="$FORK_COMMIT" SDK_REAL_HOME="$REAL_HOME" SDK_CARGO_REGISTRY="$CARGO_REGISTRY" SDK_CARGO_GIT="$CARGO_GIT"

# The local paths no file of the SDK may name: the build's directories, the checkout, the
# Rust fork, the homes and the toolchain. The pinned Rust library's own text can hold a path
# that starts with one of them (std's docs show "/root/secret_file.txt", and a builder's home
# can be /root); rustc keeps that text in the rlibs' metadata. Those paths are recorded from
# the doc comments of the library's sources before any stage runs and pass only in the Rust
# sysroot's rlibs, which are built from the library; the scan fails every other one, and any
# one in any other file.
LOCAL_PATHS=("$ROOT_DIR" "$ROOT_REAL" "$CHECKOUT" "$FORK" "$HOME" "$REAL_HOME" "$REAL_CARGO_HOME" \
    "$CACHE_REGISTRY" "$CACHE_GIT" "${RUSTUP_HOME:-$REAL_HOME/.rustup}" "$RUST_SYSROOT")
LOCAL_PATH_SCAN="$(cat <<'PY'
import os, re, sys
from pathlib import Path
mode, tree, paths = sys.argv[1], Path(sys.argv[2]), Path(sys.argv[3])
STD_RLIB = re.compile(r'lib/rust/lib/rustlib/[^/]+/lib/[^/]+\.rlib')
DOC_LINE = re.compile(rb'^[ \t]*//[/!].*$', re.MULTILINE)
needles = sorted({n.encode() for n in sys.argv[4:] if n not in ('', '/')})
PATH_BYTES = set(b'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789._~+@%=/-')
HOME_ROOTS = {b'~', b'/root', b'/Users', b'/home'}

def named(data):
    # Each needle found, with the whole path around it.
    found = set()
    for needle in needles:
        home_path = re.compile(re.escape(needle.rstrip(b'/')) + rb'''/[^/\s\x00"'`<>:]''') if needle.rstrip(b'/') in HOME_ROOTS else None
        at = data.find(needle)
        while at >= 0:
            # A home root alone is also guest data (for example passwd's /root).
            # Require a path below it; a bare tilde is prose, not a local path.
            if home_path is not None and not home_path.match(data, at):
                at = data.find(needle, at + 1)
                continue
            start, end = at, at + len(needle)
            while start > 0 and data[start - 1] in PATH_BYTES:
                start -= 1
            while end < len(data) and data[end] in PATH_BYTES:
                end += 1
            found.add((needle, data[start:end]))
            at = data.find(needle, at + 1)
    return found

files = []
for directory, _, names in os.walk(tree):
    files += [Path(directory) / name for name in names if not (Path(directory) / name).is_symlink()]
if mode == 'record':
    written = {path for f in sorted(files) if f.suffix == '.rs'
               for line in DOC_LINE.findall(f.read_bytes()) for _, path in named(line)}
    paths.write_bytes(b''.join(path + b'\n' for path in sorted(written)))
    sys.exit(0)
written = set(paths.read_bytes().splitlines())
bad = sorted(f'{f.relative_to(tree)} names {needle.decode()} ({path[:160].decode(errors="replace")})'
             for f in files for needle, path in named(f.read_bytes())
             if path not in written or not STD_RLIB.fullmatch(str(f.relative_to(tree))))
for line in bad[:20]:
    print('build-sdk: ' + line, file=sys.stderr)
sys.exit(1 if bad else 0)
PY
)"
python3 -c "$LOCAL_PATH_SCAN" record "$ROOT_DIR/rust-fork/library" "$ROOT_DIR/library-paths" "${LOCAL_PATHS[@]}" ||
    die "could not record the Rust library's own paths"

# Verify that rustc applies the same remaps used by every build stage.
. "$ROOT_DIR/sdk/builder/lib.sh"
printf '%s\n' '#[no_mangle] pub static SDK_REMAP_PROBE: &str = file!();' > "$ROOT_DIR/remap-probe.rs"
REMAP_ARGS=()
while IFS= read -r flag; do REMAP_ARGS+=("$flag"); done < <(sdk_remap_flags)
rustc --crate-type lib --emit=obj "${REMAP_ARGS[@]}" "$ROOT_DIR/remap-probe.rs" -o "$ROOT_DIR/remap-probe.o"
python3 - "$ROOT_DIR/remap-probe.o" <<'PYREMAP' || die "rustc did not apply source path remapping"
import sys
from pathlib import Path
assert b'/breenix-sdk/remap-probe.rs' in Path(sys.argv[1]).read_bytes()
PYREMAP

for stage in "$ROOT_DIR"/sdk/builder/stages/*.sh; do
    echo "build-sdk: stage $(basename "$stage")"
    (cd "$ROOT_DIR" && bash "$stage") || die "stage $(basename "$stage") failed"
done

# The license texts of what the SDK holds: Breenix's, and those of the Rust library.
python3 "$CHECKOUT/scripts/licenses.py" "$SDK_STAGE/share/doc/breenix-sdk" --sdk
mkdir -p "$SDK_STAGE/share/doc/breenix-sdk/rust"
for text in $FORK_TEXTS; do
    cp "$ROOT_DIR/rust-fork/$text" "$SDK_STAGE/share/doc/breenix-sdk/rust/"
done

# Normalize: programs 0755, everything else 0644, directories 0755.
find "$SDK_STAGE" -type d -exec chmod 0755 {} +
find "$SDK_STAGE" -type f -exec chmod 0644 {} +
for dir in "$SDK_STAGE/bin" "$SDK_STAGE/share/breenix-sdk/libexec"; do
    [ -d "$dir" ] && find "$dir" -type f -exec chmod 0755 {} +
done

# No file may name the build's directories, the checkout, the Rust fork or the home.
python3 -c "$LOCAL_PATH_SCAN" scan "$SDK_STAGE" "$ROOT_DIR/library-paths" "${LOCAL_PATHS[@]}" ||
    die "the SDK names local paths"

python3 "$CHECKOUT/scripts/userspace_generation.py" legacy "$SDK_STAGE" "$PREFIX"
if [ -d "$PREFIX" ]; then
    rmdir "$PREFIX"
fi
mkdir -p "$(dirname "$PREFIX")"
mv "$SDK_STAGE" "$PREFIX"
echo "build-sdk: built breenix-sdk $VERSION $COMMIT in $PREFIX"
