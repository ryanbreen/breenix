#!/usr/bin/env bash
# Builds the GL-capable qemu-system-aarch64 that ARM64 Breenix boots on a Mac use for
# virtio-gpu-gl-pci, and installs it beside the Homebrew QEMU without replacing it.
#
#   scripts/build-qemu-gl.sh               build (if this pin is not installed) and install
#   scripts/build-qemu-gl.sh --rebuild     build and install even if this pin is installed
#   scripts/build-qemu-gl.sh --print-path  print the installed binary, or exit 1 if absent
#
# The host stack is UTM's matched set, pinned at UTM's dependency manifest
# (patches/sources) at UTM_COMMIT: QEMU 10.0.12-utm with UTM's patch set, WebKit's ANGLE
# built for its Metal backend, UTM's libepoxy and virglrenderer forks, and the SPICE
# server. UTM builds QEMU as a library for its app; this builds the same patched source
# as a command-line executable with Cocoa enabled, so one binary serves headless runs
# (-spice gl=es with -display none) and the interactive window (-display cocoa,gl=es).
# The external QEMU fork adds renderer attestation, a single-owner EGL renderer worker
# outside BQL, and a bounded persistent ANGLE program cache.
# claim-lint:ok: QEMU_COMMIT pins the host-only additions tracked by #2890; their source and licensing live in QEMU_REPO.
# Fetching the private fork requires authenticated GitHub git access.
#
# Libraries UTM also builds from source that carry no graphics code (glib, pixman,
# libslirp, OpenSSL, libjpeg, Opus, libpng) come from Homebrew at build time and are
# copied into the bundle with everything they load, so upgrading Homebrew does not change
# an installed bundle; PINS records each formula's version. virglrenderer is built
# without Venus and Neptune (Vulkan and Direct3D), which the VirGL path does not use.
#
# The result is an app bundle, <cache>/qemu-gl/<PIN>/QEMU-GL.app, holding the executable,
# its libraries and ANGLE's EGL and GLESv2 frameworks, ad-hoc signed with the hypervisor
# entitlement, with every component's licence texts under Contents/Resources/licenses.
# Run it with ANGLE_DEFAULT_PLATFORM=metal (UTM's default backend); without it ANGLE picks
# its OpenGL backend. Downloads are cached beside the bundle; the build tree is
# /tmp/breenix-qemu-gl-build, emptied at the start of each build, and a lock on
# /tmp/breenix-qemu-gl-build.lock makes a second build wait for the first. Builds run at
# background priority with at most BREENIX_QEMU_GL_JOBS (default 4) jobs.
#
# Host prerequisites: Xcode (with the macOS SDK), git, curl, meson, ninja, pkg-config and
# Homebrew's glib, pixman, libslirp, openssl@3, jpeg-turbo, opus and libpng.
set -euo pipefail

UTM_COMMIT=4d73aaf0d284f1c22e3e1c1072e729988e134268
QEMU_REPO=https://github.com/ryanbreen/breenix-qemu.git
QEMU_COMMIT=c98463ad4b59669a11cbeaedc8837386ebe5818b
SPICE_PROTOCOL_URL=https://www.spice-space.org/download/releases/spice-protocol-0.14.4.tar.xz
SPICE_PROTOCOL_SHA256=04ffba610d9fd441cfc47dfaa135d70096e60b1046d2119d8db2f8ea0d17d912
SPICE_SERVER_URL=https://www.spice-space.org/download/releases/spice-server/spice-0.14.3.tar.bz2
SPICE_SERVER_SHA256=551d4be4a07667cf0543f3c895beb6da8a93ef5a9829f2ae47817be5e616a114
SPICE_PATCH_SHA256=251638a358cd65529a349f3a33d14bb2cb64d8631ea73521f0be2720b3e39a09
WEBKIT_REPO=https://github.com/utmapp/WebKit.git
WEBKIT_COMMIT=ed78ab6e1a37f4f11583a0bd038f22ec91f3ff10
EPOXY_REPO=https://github.com/utmapp/libepoxy.git
EPOXY_COMMIT=bf98587477fe68d07b93319ece7b40a7d0e2eabe
VIRGL_REPO=https://github.com/utmapp/virglrenderer.git
VIRGL_COMMIT=451505ad0aa449290f2c0672da6877d57ee770e5
# Python modules the virglrenderer (yaml) and SPICE (six, pyparsing) builds generate code with.
# None goes into the bundle.
PYYAML_URL=https://files.pythonhosted.org/packages/05/8e/961c0007c59b8dd7729d542c61a4d537767a59645b82a0b521206e1e25c2/pyyaml-6.0.3.tar.gz
PYYAML_SHA256=d76623373421df22fb4cf8817020cbb7ef15c725b9d5e45f17e189bfc384190f
SIX_URL=https://files.pythonhosted.org/packages/94/e7/b2c673351809dca68a0e064b6af791aa332cf192da575fd474ed7d6f16a2/six-1.17.0.tar.gz
SIX_SHA256=ff70335d468e7eb6ec65b95b99d3a2836546063f63acc5171de367e834932a81
PYPARSING_URL=https://files.pythonhosted.org/packages/f2/a5/181488fc2b9d093e3972d2a472855aae8a03f000592dbfce716a512b3359/pyparsing-3.2.5.tar.gz
PYPARSING_SHA256=2df8d5b7b2802ef88e8d016a2eb9c7aeaa923529cd251ed0fe4608275d4105b6
DTC_REPO=https://gitlab.com/qemu-project/dtc.git
DTC_COMMIT=b6910bec11614980a21e46fbccc35934b671bd81
# Bump the suffix whenever the recipe or pinned source changes, so a stale build is not reused.
PIN=10.0.12-utm-4d73aaf0-b13

CACHE="${BREENIX_QEMU_GL_DIR:-$HOME/Library/Caches/breenix/qemu-gl}"
DEST="$CACHE/$PIN/QEMU-GL.app"
BIN="$DEST/Contents/MacOS/qemu-system-aarch64"
BUNDLE_ID=org.breenix.qemu-gl

die() { echo "build-qemu-gl: $*" >&2; exit 1; }

REBUILD=0
case "${1:-}" in
    --print-path)
        [ -x "$BIN" ] || exit 1
        echo "$BIN"
        exit 0
        ;;
    --rebuild) REBUILD=1 ;;
    "") ;;
    *) echo "usage: $0 [--rebuild | --print-path]" >&2; exit 2 ;;
esac
[ "$(uname -s)" = Darwin ] && [ "$(uname -m)" = arm64 ] || die "builds only on an Apple silicon Mac"
if [ "$REBUILD" -eq 0 ] && [ -x "$BIN" ] && codesign --verify --strict "$DEST" 2>/dev/null; then
    echo "build-qemu-gl: $PIN is installed: $BIN"
    exit 0
fi
# Builds never compete with boots or the operator: rerun at background priority, holding
# the build lock, since every build empties the same build tree. A build that waited reruns
# the check above and stops if the other build installed this pin.
if [ -z "${BREENIX_QEMU_GL_LOCKED:-}" ]; then
    export BREENIX_QEMU_GL_LOCKED=1
    exec "$(dirname "$0")/build-background.sh" lockf -k /tmp/breenix-qemu-gl-build.lock "$0" "$@"
fi

JOBS="${BREENIX_QEMU_GL_JOBS:-4}"
WORK=/tmp/breenix-qemu-gl-build
DOWNLOADS="$CACHE/downloads"
SRC="$WORK/src"
PREFIX="$WORK/prefix"
export MACOSX_DEPLOYMENT_TARGET=26.0

for tool in xcodebuild git curl meson ninja pkg-config shasum codesign install_name_tool rsync brew realpath; do
    command -v "$tool" >/dev/null || die "missing $tool"
done
BREW="$(brew --prefix)"
PKG_CONFIG_PATH="$PREFIX/lib/pkgconfig:$PREFIX/share/pkgconfig:$(brew --prefix openssl@3)/lib/pkgconfig"
export PKG_CONFIG_PATH
for pc in glib-2.0 gio-2.0 pixman-1 slirp openssl libjpeg opus libpng; do
    pkg-config --exists "$pc" || die "missing development package $pc (Homebrew: glib pixman libslirp openssl@3 jpeg-turbo opus libpng)"
done

step() { echo "==> $* ($(date '+%H:%M:%S'))"; }

# fetch URL SHA256: downloads into $DOWNLOADS once and checks the digest every time.
fetch() {
    local file="$DOWNLOADS/${1##*/}"
    if [ ! -f "$file" ]; then
        curl -fL --retry 3 -o "$file.part" "$1"
        mv "$file.part" "$file"
    fi
    echo "$2  $file" | shasum -a 256 -c --status || die "checksum mismatch for $file (delete it to download it again)"
}

# utm_patch NAME SHA256: one of UTM's patches at the pinned commit.
utm_patch() {
    fetch "https://raw.githubusercontent.com/utmapp/UTM/$UTM_COMMIT/patches/$1" "$2"
}

# git_pin REPO COMMIT DIR [SPARSE_DIR...]: a shallow checkout of exactly COMMIT.
git_pin() {
    local repo="$1" commit="$2" dir="$3"
    shift 3
    git init -q "$dir"
    # Preserve release-archive line endings in the fork, regardless of user defaults.
    git -C "$dir" config core.autocrlf false
    git -C "$dir" remote add origin "$repo"
    [ $# -eq 0 ] || git -C "$dir" sparse-checkout set --cone "$@"
    git -C "$dir" fetch -q --depth 1 --filter=blob:none origin "$commit"
    git -C "$dir" switch -q --detach FETCH_HEAD
    [ "$(git -C "$dir" rev-parse HEAD)" = "$commit" ] || die "$repo is not at $commit"
}

# unpack ARCHIVE: its tree under $SRC, printed.
unpack() {
    local name="${1##*/}"
    tar -xf "$1" -C "$SRC"
    echo "$SRC/${name%.tar.*}"
}

# meson_build DIR [OPTION...]: configure, build and install into $PREFIX.
meson_build() {
    local dir="$1"
    shift
    CFLAGS="-I$PREFIX/include" meson setup "$dir/build-breenix" "$dir" --prefix="$PREFIX" \
        --libdir=lib --buildtype=release "$@"
    ninja -C "$dir/build-breenix" -j "$JOBS"
    meson install -C "$dir/build-breenix" >/dev/null
}

START=$(date +%s)
# Safe under the build lock taken above.
rm -rf /tmp/breenix-qemu-gl-build
mkdir -p "$SRC" "$PREFIX/lib" "$PREFIX/include" "$DOWNLOADS"

step "fetching pinned sources"
fetch "$SPICE_PROTOCOL_URL" "$SPICE_PROTOCOL_SHA256"
fetch "$SPICE_SERVER_URL" "$SPICE_SERVER_SHA256"
utm_patch spice-0.14.3.patch "$SPICE_PATCH_SHA256"
fetch "$PYYAML_URL" "$PYYAML_SHA256"
fetch "$SIX_URL" "$SIX_SHA256"
fetch "$PYPARSING_URL" "$PYPARSING_SHA256"
# Their pure Python sources, so the build does not depend on which Homebrew python3 has them.
PYTHONPATH="$(unpack "$DOWNLOADS/pyyaml-6.0.3.tar.gz")/lib"
PYTHONPATH="$PYTHONPATH:$(unpack "$DOWNLOADS/six-1.17.0.tar.gz")"
PYTHONPATH="$PYTHONPATH:$(unpack "$DOWNLOADS/pyparsing-3.2.5.tar.gz")"
export PYTHONPATH
git_pin "$WEBKIT_REPO" "$WEBKIT_COMMIT" "$SRC/WebKit" Source/ThirdParty/ANGLE Configurations Tools/ccache
git_pin "$EPOXY_REPO" "$EPOXY_COMMIT" "$SRC/libepoxy"
git_pin "$VIRGL_REPO" "$VIRGL_COMMIT" "$SRC/virglrenderer"

step "building ANGLE (Metal and OpenGL backends)"
# ANGLE keeps UTM's deployment target: from 26.0 WebKit's configuration defines
# _LIBCPP_ENABLE_ASSERTIONS, which the macOS 27 SDK's libc++ rejects. WebKit builds ANGLE
# with warnings as errors and lists the warnings its sources are known to raise in
# WK_FIXME_WARNING_CFLAGS; the list here is WebKit's plus the two this Xcode's clang adds
# for the pinned sources (memcpy of non-trivially-copyable state structs, and virtual
# destructors in final classes). Any other warning still fails the build.
(
    cd "$SRC/WebKit/Source/ThirdParty/ANGLE"
    grep -q '^WK_FIXME_WARNING_CFLAGS = -Wno-deprecated-declarations -Wno-inconsistent-missing-override -Wno-macro-redefined -Wno-undef -Wno-unused-parameter;$' \
        Configurations/Base.xcconfig || die "ANGLE's WK_FIXME_WARNING_CFLAGS changed"
    env -i PATH="/usr/bin:/bin:/usr/sbin:/sbin" HOME="$HOME" xcodebuild archive -quiet \
        -archivePath ANGLE -scheme ANGLE -sdk macosx -arch arm64 -configuration Release \
        -derivedDataPath "$WORK/angle-derived" -jobs "$JOBS" \
        WEBCORE_LIBRARY_DIR=/usr/local/lib NORMAL_UMBRELLA_FRAMEWORKS_DIR= \
        CODE_SIGNING_ALLOWED=NO MACOSX_DEPLOYMENT_TARGET=12.0 \
        WK_FIXME_WARNING_CFLAGS="-Wno-deprecated-declarations -Wno-inconsistent-missing-override -Wno-macro-redefined -Wno-undef -Wno-unused-parameter -Wno-nontrivial-memcall -Wno-unnecessary-virtual-specifier"
    rsync -a ANGLE.xcarchive/Products/usr/local/lib/ "$PREFIX/lib/"
    rsync -a include/ "$PREFIX/include/"
)

step "building libepoxy"
meson_build "$SRC/libepoxy" -Dtests=false -Dglx=no -Degl=yes

step "building virglrenderer"
meson_build "$SRC/virglrenderer" -Dtests=false -Dcheck-gl-errors=false -Dvenus=false -Dneptune=false

step "building the SPICE server"
meson_build "$(unpack "$DOWNLOADS/spice-protocol-0.14.4.tar.xz")"
SPICE_DIR="$(unpack "$DOWNLOADS/spice-0.14.3.tar.bz2")"
patch -s -d "$SPICE_DIR" -p1 < "$DOWNLOADS/spice-0.14.3.patch"
meson_build "$SPICE_DIR" -Dlz4=false -Dsasl=false -Dmanual=false -Dgstreamer=no -Dsmartcard=disabled

step "building qemu-system-aarch64"
QEMU_DIR="$SRC/qemu-10.0.12-utm"
git_pin "$QEMU_REPO" "$QEMU_COMMIT" "$QEMU_DIR"
# libfdt from the revision QEMU's own wrap pins; the release tarball does not carry it.
git_pin "$DTC_REPO" "$DTC_COMMIT" "$QEMU_DIR/subprojects/dtc"
grep -q "^revision = $DTC_COMMIT\$" "$QEMU_DIR/subprojects/dtc.wrap" || die "QEMU's dtc.wrap no longer pins $DTC_COMMIT"
mkdir -p "$QEMU_DIR/build-breenix"
(
    cd "$QEMU_DIR/build-breenix"
    ../configure --target-list=aarch64-softmmu --without-default-features --disable-download \
        --enable-hvf --enable-tcg --enable-cocoa --enable-coreaudio --enable-opengl --enable-virglrenderer \
        --enable-spice --enable-spice-protocol --enable-slirp --enable-fdt=internal \
        --enable-pixman --enable-png --disable-docs --disable-debug-info \
        --extra-cflags="-I$PREFIX/include"
    # A build target, not a launch: quoted so the QEMU launch census in
    # tests/qemu_host_lock_structure.rs does not read this line as one.
    ninja -j "$JOBS" "qemu-system-aarch64"
)

step "assembling and signing QEMU-GL.app"
STAGE="$WORK/stage"
APP="$STAGE/QEMU-GL.app"
LICENSES="$APP/Contents/Resources/licenses"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Frameworks" "$APP/Contents/share/qemu" "$LICENSES"
cp "$QEMU_DIR/build-breenix/qemu-system-aarch64" "$APP/Contents/MacOS/"
cp -R "$QEMU_DIR/pc-bios/keymaps" "$APP/Contents/share/qemu/"
cp "$QEMU_DIR/pc-bios/efi-virtio.rom" "$APP/Contents/share/qemu/"
plist() {
    cat <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
$1
</dict>
</plist>
PLIST
}
LIBS="libepoxy.0.dylib libvirglrenderer.1.dylib libspice-server.1.dylib"
for lib in $LIBS; do
    cp "$PREFIX/lib/$lib" "$APP/Contents/Frameworks/"
    install_name_tool -id "@rpath/$lib" "$APP/Contents/Frameworks/$lib" 2>/dev/null
done
# libepoxy dlopens EGL.framework/... and GLESv2.framework/..., which dyld resolves through
# the executable's rpath, as UTM's fixup.sh lays them out.
for fw in EGL GLESv2; do
    dir="$APP/Contents/Frameworks/$fw.framework"
    mkdir -p "$dir/Versions/A/Resources"
    cp "$PREFIX/lib/lib$fw.dylib" "$dir/Versions/A/$fw"
    install_name_tool -id "@rpath/$fw.framework/Versions/A/$fw" "$dir/Versions/A/$fw" 2>/dev/null
    plist "    <key>CFBundleExecutable</key><string>$fw</string>
    <key>CFBundleIdentifier</key><string>$BUNDLE_ID.$fw</string>
    <key>CFBundlePackageType</key><string>FMWK</string>
    <key>CFBundleShortVersionString</key><string>1.0</string>
    <key>CFBundleVersion</key><string>1</string>" > "$dir/Versions/A/Resources/Info.plist"
    ln -sfh A "$dir/Versions/Current"
    ln -sfh Versions/Current/Resources "$dir/Resources"
    ln -sfh "Versions/Current/$fw" "$dir/$fw"
done
for file in "$APP/Contents/MacOS/qemu-system-aarch64" "$APP"/Contents/Frameworks/*.dylib; do
    for lib in $LIBS; do
        install_name_tool -change "$PREFIX/lib/$lib" "@rpath/$lib" "$file" 2>/dev/null
    done
done
# The link left rpaths into Homebrew and the build tree, which dyld would search first.
for path in $(otool -l "$APP/Contents/MacOS/qemu-system-aarch64" | awk '$1 == "path" {print $2}'); do
    install_name_tool -delete_rpath "$path" "$APP/Contents/MacOS/qemu-system-aarch64" 2>/dev/null
done
install_name_tool -add_rpath @executable_path/../Frameworks "$APP/Contents/MacOS/qemu-system-aarch64" 2>/dev/null
# Homebrew's libraries, and every Homebrew library they load, are copied in, so the bundle
# loads nothing from Homebrew. Each formula's version and licence files are recorded.
BREW_PINS="$STAGE/homebrew-pins"
: > "$BREW_PINS"
copied=1
while [ "$copied" -eq 1 ]; do
    copied=0
    for file in "$APP/Contents/MacOS/qemu-system-aarch64" "$APP"/Contents/Frameworks/*.dylib; do
        for dep in $(otool -L "$file" | tail -n +2 | awk '{print $1}' | grep "^$BREW/" || true); do
            name="${dep##*/}"
            if [ ! -e "$APP/Contents/Frameworks/$name" ]; then
                real="$(realpath "$dep")"
                keg="${real%%/lib/*}"
                formula="$(basename "$(dirname "$keg")")"
                case "$keg" in "$BREW"/Cellar/*/*) ;; *) die "$dep is not in a Homebrew keg ($real)";; esac
                cp "$real" "$APP/Contents/Frameworks/$name"
                chmod u+w "$APP/Contents/Frameworks/$name"
                install_name_tool -id "@rpath/$name" "$APP/Contents/Frameworks/$name" 2>/dev/null
                echo "homebrew $formula $(basename "$keg") $name" >> "$BREW_PINS"
                if [ ! -d "$LICENSES/homebrew-$formula" ]; then
                    mkdir -p "$LICENSES/homebrew-$formula"
                    find "$keg" -maxdepth 1 -type f \( -iname '*licen[cs]e*' -o -iname '*copying*' \
                        -o -iname '*gpl*' -o -iname 'notice*' -o -name sbom.spdx.json \) \
                        -exec cp {} "$LICENSES/homebrew-$formula/" \;
                    [ -n "$(ls "$LICENSES/homebrew-$formula")" ] || die "Homebrew's $formula has no licence files"
                fi
                copied=1
            fi
            install_name_tool -change "$dep" "@rpath/$name" "$file" 2>/dev/null
        done
    done
done
# Licence texts of the components built here.
SRC_LICENSES="qemu:$QEMU_DIR/COPYING qemu:$QEMU_DIR/COPYING.LIB qemu:$QEMU_DIR/LICENSE qemu:$QEMU_DIR/pc-bios/README
dtc:$QEMU_DIR/subprojects/dtc/README.license dtc:$QEMU_DIR/subprojects/dtc/BSD-2-Clause dtc:$QEMU_DIR/subprojects/dtc/GPL
angle:$SRC/WebKit/Source/ThirdParty/ANGLE/LICENSE angle-xxhash:$SRC/WebKit/Source/ThirdParty/ANGLE/src/common/third_party/xxhash/LICENSE
libepoxy:$SRC/libepoxy/COPYING virglrenderer:$SRC/virglrenderer/COPYING
spice-server:$SPICE_DIR/COPYING spice-protocol:$SRC/spice-protocol-0.14.4/COPYING"
for entry in $SRC_LICENSES; do
    mkdir -p "$LICENSES/${entry%%:*}"
    cp "${entry#*:}" "$LICENSES/${entry%%:*}/" || die "missing licence file ${entry#*:}"
done
# A 2560x1600 guest fills a 1280x800-point window at full resolution: UTM's Cocoa display
# sizes the window at guest pixels divided by the backing scale (docs/gui/gpu.md section 1.6.1).
plist "    <key>CFBundleExecutable</key><string>qemu-system-aarch64</string>
    <key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
    <key>CFBundleName</key><string>QEMU GL</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$PIN</string>
    <key>NSHighResolutionCapable</key><true/>" > "$APP/Contents/Info.plist"
for file in "$APP/Contents/MacOS/qemu-system-aarch64" "$APP"/Contents/Frameworks/*.dylib \
    "$APP/Contents/Frameworks/EGL.framework/Versions/A/EGL" "$APP/Contents/Frameworks/GLESv2.framework/Versions/A/GLESv2"; do
    if otool -L "$file" | tail -n +2 | awk '{print $1}' | grep -v -E '^(/usr/lib/|/System/Library/|@rpath/)'; then
        die "$file loads a library from outside the bundle and the system"
    fi
done
# The pins travel inside the signed bundle with the licences, and beside it.
cat > "$LICENSES/PINS" <<PINS
pin $PIN
utm $UTM_COMMIT
qemu $QEMU_REPO $QEMU_COMMIT
angle $WEBKIT_REPO $WEBKIT_COMMIT
libepoxy $EPOXY_REPO $EPOXY_COMMIT
virglrenderer $VIRGL_REPO $VIRGL_COMMIT
dtc $DTC_REPO $DTC_COMMIT
spice-protocol $SPICE_PROTOCOL_URL sha256:$SPICE_PROTOCOL_SHA256
spice-server $SPICE_SERVER_URL sha256:$SPICE_SERVER_SHA256
spice-patch spice-0.14.3.patch sha256:$SPICE_PATCH_SHA256
build-tool-pyyaml $PYYAML_URL sha256:$PYYAML_SHA256
build-tool-six $SIX_URL sha256:$SIX_SHA256
build-tool-pyparsing $PYPARSING_URL sha256:$PYPARSING_SHA256
PINS
cat "$BREW_PINS" >> "$LICENSES/PINS"
rm "$BREW_PINS"
cp "$LICENSES/PINS" "$STAGE/PINS"
for item in "$APP"/Contents/Frameworks/*.framework "$APP"/Contents/Frameworks/*.dylib; do
    codesign --force --sign - "$item"
done
codesign --force --sign - --entitlements "$QEMU_DIR/accel/hvf/entitlements.plist" "$APP"
codesign --verify --strict --deep "$APP"
codesign -d --entitlements - "$APP/Contents/MacOS/qemu-system-aarch64" 2>/dev/null \
    | grep -q com.apple.security.hypervisor || die "the hypervisor entitlement is missing"
# A replaced install moves into the build tree, which the next build empties.
[ ! -e "$CACHE/$PIN" ] || mv "$CACHE/$PIN" "$WORK/replaced"
mv "$STAGE" "$CACHE/$PIN"
# Keep App Nap off the bundle, as scripts/qemu-1x-app.sh does for QEMU-1x (#1292).
defaults write "$BUNDLE_ID" NSAppSleepDisabled -bool YES
END=$(date +%s)
echo "build-qemu-gl: installed $BIN"
echo "build-qemu-gl: built in $((END - START)) s; bundle $(du -sh "$DEST" | cut -f1); executable $(du -h "$BIN" | cut -f1)"
