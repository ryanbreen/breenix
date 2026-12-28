#!/bin/sh
set -eu
export LC_ALL=C

if [ "$#" -lt 1 ] || [ "$#" -gt 3 ]; then
    echo "usage: $0 OUTPUT_DIRECTORY [x86_64|aarch64] [sysv|both]" >&2
    exit 2
fi
arch=${2:-x86_64}
hash_style=${3:-sysv}
case "$arch" in
    x86_64|aarch64) ;;
    *) exit 2 ;;
esac
case "$hash_style" in
    sysv|both) ;;
    *) exit 2 ;;
esac

src=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
mkdir -p "$1/lib/private"
out=$(CDPATH='' cd -- "$1" && pwd)
cd "$out"

clang=${BREENIX_TOOLCHAIN_CLANG:-clang}
lld=${BREENIX_TOOLCHAIN_LLD:-ld.lld}
readelf=${BREENIX_TOOLCHAIN_READELF:-llvm-readelf}
nm=${BREENIX_TOOLCHAIN_NM:-llvm-nm}
for name in main outer inner; do
    "$clang" --target="$arch-unknown-none-elf" -std=c17 -ffreestanding \
        -nostdinc -fno-stack-protector -fPIC -Wall -Wextra -Werror \
        -c "$src/$name.c" -o "$name.o"
done

"$lld" -shared --hash-style="$hash_style" -z relro -z now --soname=libinner.so -fini=inner_fini \
    -o lib/private/libinner.so inner.o
"$lld" -shared --hash-style="$hash_style" -z relro -z now --soname=libouter.so \
    --enable-new-dtags -rpath '${ORIGIN}/private' -o lib/libouter.so \
    outer.o lib/private/libinner.so
"$lld" -pie --hash-style="$hash_style" -z relro -z now --export-dynamic \
    --dynamic-linker=/lib/ld-breenix.so --enable-new-dtags \
    -rpath '$ORIGIN/missing:$ORIGIN/lib' -o fixture main.o lib/libouter.so

set -- fixture lib/libouter.so lib/private/libinner.so
case "$arch" in
    x86_64) model=local-dynamic; tls_source=tls ;;
    aarch64) model=global-dynamic; tls_source=tls-aarch64 ;;
esac
"$clang" --target="$arch-unknown-none-elf" -std=c17 -ffreestanding \
    -nostdinc -fno-stack-protector -fPIC -ftls-model="$model" \
    -Wall -Wextra -Werror -c "$src/$tls_source.c" -o tls.o
"$lld" -shared --hash-style="$hash_style" -z relro -z now -o libtls.so tls.o
set -- "$@" libtls.so

for name in collide-first collide-second; do
    "$clang" --target="$arch-unknown-none-elf" -std=c17 -ffreestanding \
        -nostdinc -fno-stack-protector -fPIC -Wall -Wextra -Werror \
        -c "$src/$name.c" -o "$name.o"
    "$lld" -shared --hash-style="$hash_style" -z relro -z now -o "lib$name.so" "$name.o"
done
set -- "$@" libcollide-first.so libcollide-second.so

for file do
    "$readelf" -W -r -d -l "$file" > "$file.readelf"
    "$nm" -P --defined-only "$file" > "$file.nm"
done
