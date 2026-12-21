#!/bin/sh
# battery: archive-roundtrip. A project tree is packed with tar, cpio, and zip,
# squeezed by gzip, bzip2, xz, lzma, zstd, and lzop, encoded as text, split,
# rejoined, unpacked, and compared with the original at each stage.
# Run by userland/battery (see userland/batteries/README.md), one line a step.
# locale: C
# mask: encoded .gz,.tgz,.bz2,.xz,.lzma,.zst,.lzo,.zip,.uu compressed formats allow many encodings of one input; steps check them by round trip and listing
# commands:
#   awk
#   base32
#   base64
#   bunzip2
#   bzcat
#   bzip2
#   cat
#   chmod
#   cksum
#   cmp
#   cp
#   cpio
#   diff
#   file
#   find
#   gunzip
#   gzip
#   head
#   ln
#   ls
#   lzcat
#   lzop
#   mkdir
#   mv
#   od
#   readlink
#   rm
#   rmdir
#   sed
#   seq
#   sha256sum
#   sort
#   split
#   stat
#   tail
#   tar
#   touch
#   unlzma
#   unxz
#   unzip
#   unzstd
#   uudecode
#   uuencode
#   wc
#   xz
#   xzcat
#   zcat
#   zip
#   zipinfo
#   zstd
#   zstdcat
# end
# Finish the tree: a generated binary file and an empty directory.
seq 0 255 | awk '{ printf "%c", $1 }' > project/data/bytes.bin
cat project/data/bytes.bin project/data/bytes.bin project/data/bytes.bin project/data/bytes.bin > project/data/blob.bin
od -A x -t x1z -N 48 project/data/blob.bin
wc -c project/data/bytes.bin project/data/blob.bin
mkdir -p project/empty project/src/include
cp -p project/src/count.c project/src/include/count-copy.c
ln -s ../docs/README project/src/README.link
chmod 0755 project/src/Makefile
chmod 0600 project/data/people.csv
touch -d '2026-01-03 04:05:06' project/data/blob.bin
touch -h -d '2026-01-02 00:00:00' project/src/README.link
touch -d '2026-01-01 00:00:00' project project/data project/empty project/src project/src/include project/data/bytes.bin
find project | sort
find project -type f -newer project/docs/README | sort
find project -type l -print
find project -empty -type d
stat -c '%n %s %a %F' project/data/blob.bin project/src/Makefile project/src/README.link
ls -1 project/src
ls -R project
sha256sum project/data/* project/docs/* project/src/*.c project/src/Makefile > manifest.sha256
cat manifest.sha256
# tar, uncompressed.
tar --format=ustar --owner=0 --group=0 --numeric-owner --sort=name -cf project.tar project
tar -tf project.tar
tar -tvf project.tar
sha256sum project.tar
mkdir out1
tar -xf project.tar -C out1
diff -r project out1/project
sed 's| project/| out1/project/|' manifest.sha256 | sha256sum -c
stat -c '%n %a' out1/project/src/Makefile out1/project/data/people.csv
readlink out1/project/src/README.link
tar --format=ustar --owner=0 --group=0 --numeric-owner --sort=name --transform 's,^project,renamed,' -cf renamed.tar project/docs
tar -tf renamed.tar
mkdir out2
tar -xf project.tar -C out2 --strip-components=2 project/docs
ls -1 out2
tar --format=ustar --owner=0 --group=0 --numeric-owner -rf renamed.tar project/data/people.csv
tar -tvf renamed.tar
tar --format=ustar --sort=name -cf - project/docs | tar -df - project/docs
tar -tvf project.tar project/docs/README project/src/README.link
touch -d '2026-01-01 00:00:00' project.tar
# gzip.
gzip -n -9 -c project.tar > project.tar.gz
gzip -t project.tar.gz
zcat project.tar.gz | cmp - project.tar
gunzip -c project.tar.gz | sha256sum
cp project.tar.gz copy.tar.gz
gzip -d copy.tar.gz
cmp copy.tar project.tar
gzip -1 -n < project/docs/poem.txt | gzip -d | diff - project/docs/poem.txt
cp -p project/docs/README readme
gzip -n -k readme
gunzip -f readme.gz
cmp readme project/docs/README
gzip -c project/docs/poem.txt project/docs/README | gzip -d | wc -l
# bzip2.
bzip2 -9 -c project.tar > project.tar.bz2
bzip2 -t project.tar.bz2
bzcat project.tar.bz2 | cmp - project.tar
bunzip2 -c project.tar.bz2 | sha256sum
cp -p project/data/access.log access.log
bzip2 -k -1 access.log
bzip2 -d -c access.log.bz2 | tail -n 2
# xz and lzma.
xz -6 -c project.tar > project.tar.xz
xz -t project.tar.xz
xz -dc project.tar.xz | sha256sum
xz --format=lzma -c project.tar > project.tar.lzma
lzcat project.tar.lzma | wc -c
unxz -c project.tar.xz | cmp - project.tar
xzcat project.tar.xz | tar -tf - | head -n 4
# zstd.
zstd -q -19 -c project.tar > project.tar.zst
zstd -t -q project.tar.zst
zstd -dc project.tar.zst | cmp - project.tar
zstdcat project.tar.zst | sha256sum
cp project/docs/poem.txt poem.txt
zstd -q --rm -o poem.zst poem.txt
unzstd -q poem.zst -o poem.txt
cmp poem.txt project/docs/poem.txt
# lzop and lzma.
lzop -c project.tar > project.tar.lzo
lzop -t project.tar.lzo
lzop -dc project.tar.lzo | cmp - project.tar
unlzma -c project.tar.lzma | cmp - project.tar
# Compressed tar, both ways.
tar --format=ustar --owner=0 --group=0 --numeric-owner --sort=name --mtime=@1767225600 -cf - project | gzip -n > project.tgz
tar -tzf project.tgz | wc -l
mkdir out3
tar -xjf project.tar.bz2 -C out3
tar -xJf project.tar.xz -C out3 project/src/count.c
diff -r project out3/project
od -A d -t x1 -N 8 project.tar.xz
od -A d -t x1 -N 4 project.tar.zst
cksum project.tar
file -b project.tar project.tar.gz project.tar.bz2 project.tar.xz project.tar.zst
# cpio.
find project | sort | cpio -o -H newc --reproducible -R 0:0 > project.cpio
cpio -it < project.cpio
cpio -itv --quiet < project.cpio
mkdir out4
cpio -idm --quiet -D out4 < project.cpio
diff -r project out4/project
find project/docs | sort | cpio -o -H odc --reproducible -R 0:0 --quiet | sha256sum
# zip.
find project | sort | zip -X -q -@ project.zip
unzip -l project.zip
mkdir out5
unzip -q -d out5 project.zip
diff -r project out5/project
unzip -p project.zip project/docs/README | head -n 3
zipinfo -1 project.zip
zip -d project.zip 'project/data/*'
zipinfo -1 project.zip | wc -l
zip -X -j -q flat.zip project/docs/poem.txt project/src/count.c
unzip -l flat.zip | tail -n 1
# Text encodings, splitting, and joining.
uuencode project.tar.gz project.tar.gz > tgz.uu
head -n 1 tgz.uu
uudecode -o decoded.tgz tgz.uu
cmp decoded.tgz project.tar.gz
uuencode -m project/data/bytes.bin bytes > bytes.b64
tail -n 2 bytes.b64
base64 project/data/bytes.bin | base64 -d | cmp - project/data/bytes.bin
base32 project/docs/README | head -n 2
split -b 4096 -d project.tar part.
ls -1 part.*
cat part.0* | cmp - project.tar
split -n 3 project/data/blob.bin blob.
wc -c blob.aa blob.ab blob.ac
cat blob.aa blob.ab blob.ac | sha256sum
# Clean up, then compare what is left.
rm -r out1 out2 out3 out4 out5
rm part.0* blob.a?
mv project.tar.gz kept.tar.gz
rmdir project/empty
find . -maxdepth 1 -type f -name '*.tar*' | sort
zcat kept.tar.gz | sha256sum
sha256sum copy.tar
cmp decoded.tgz kept.tar.gz
