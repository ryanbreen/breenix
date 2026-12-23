#!/bin/sh
# Build the inputs that the suites of nm, strip, objcopy, objdump, and readelf share,
# with the assembler, compiler, and linker of the pinned reference image.
set -e
map=-ffile-prefix-map=$PWD=.
so='-shared -fPIC -nostdlib -Wl,--hash-style=both,-z,max-page-size=4096'
as kinds.s -o kinds.o
sed 's/caf../cafe/' kinds.s | LC_ALL=C as -o plain.o -
as stabs.s -o stabs.o
as isa.s -o isa.o
gcc -g -O1 "$map" -c lines.c -o lines.o
gcc -g -gz=zlib -O1 "$map" -c lines.c -o packed.o
# shellcheck disable=SC2086
gcc -g -O1 "$map" $so lines.c -o lines.so
# Without the driver's last step, the .dwo sections stay in the object.
gcc -g -O1 "$map" -gsplit-dwarf -S split.c -o split.s
as split.s -o split.o
gcc -g -O1 "$map" -gsplit-dwarf -c split.c -o part.o
gcc -gctf -O1 "$map" -Wa,--gsframe -c split.c -o types.o
gcc -flto -frandom-seed=split -O1 "$map" -c split.c -o lto.o
strip -s -o bare1.o lines.o
strip -s -o bare2.o split.o
touch -d @1000000000 bare1.o
touch -d @1100000000 bare2.o
ar rcU dated.a bare1.o bare2.o
ar rcD pair.a lines.o split.o
objcopy --compress-debug-sections=zlib-gnu lines.o gnu.o
objcopy --only-keep-debug lines.o lines.dbg
objcopy -g --add-gnu-debuglink=lines.dbg lines.o bare.o
printf 'Not an object.\n' >notes.txt
ar rcD mixed.a lines.o notes.txt
# The program of the versions fixture, which goes beside these files.
strip --strip-section-headers -o headless demo
