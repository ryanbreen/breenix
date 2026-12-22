#!/bin/sh
# battery: bytes-tar. A project tree is archived with tar under fixed owners,
# times, and order, filtered, transformed, appended to, cut down, and unpacked;
# then files are cut and patched by the byte with dd and truncate, searched with
# strings, summed, and viewed with head, tail, cat, tac, nl, cut, wc, and tee.
# Run by userland/battery (see userland/batteries/README.md), one line a step.
# locale: C
# commands:
#   cat
#   cp
#   cut
#   dd
#   find
#   head
#   ln
#   ls
#   mkdir
#   nl
#   od
#   sort
#   strings
#   sum
#   tac
#   tail
#   tar
#   tee
#   touch
#   tr
#   truncate
#   wc
# end
# Archives with fixed owners, times, and order.
tar -cf proj.tar --sort=name --owner=0 --group=0 --numeric-owner --mtime=@1767225600 proj
tar -tf proj.tar
tar -tvf proj.tar --numeric-owner --utc
tar -tvf proj.tar --full-time --numeric-owner proj/src
tar -tf proj.tar -R | head -n 4
tar -cf small.tar --sort=name --owner=0 --group=0 --numeric-owner --mtime='2026-02-01 12:00' -T list.txt
tar -tvf small.tar --numeric-owner
tar -cf nolog.tar --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 -X skip.txt proj
tar -tf nolog.tar
tar -cf clean.tar --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 --exclude-vcs --exclude-backups --exclude-caches proj
tar -tf clean.tar
tar -cf tagged.tar --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 --exclude-caches-all --exclude='*.c' proj
tar -tf tagged.tar
tar -cf under.tar --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 --exclude-tag-under=CACHEDIR.TAG --exclude=.svn proj
tar -tf under.tar
tar -cf flat.tar --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 --no-recursion proj proj/src proj/README
tar -tf flat.tar
tar -cf moved.tar --sort=name --owner=7 --group=8 --numeric-owner --mode=go-rwx --mtime=@0 --transform='s,^proj,seeds,' proj/src proj/README
tar -tvf moved.tar --numeric-owner
tar -tvf moved.tar --numeric-owner --show-stored-names --transform='s,^seeds,lib,'
tar -cf ustar.tar --format=ustar --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 proj/doc proj/README
tar -cf v7.tar --format=v7 --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 proj/README
tar -cf block.tar -b 4 --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 proj/README
tar -cf rec.tar --record-size=1024 --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 proj/README
wc -c proj.tar small.tar ustar.tar v7.tar block.tar rec.tar
tar -cf - --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 --null -T list0.txt | tar -tf -
tar -cf - -V 'Seeds 2026' --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 proj/README | tar -tf -
tar -cf - -V 'Seeds 2026' --owner=0 --group=0 --numeric-owner --mtime=@0 proj/README | tar --test-label -f -
tar -cf - -V 'Seeds 2026' --owner=0 --group=0 --numeric-owner --mtime=@0 proj/README | tar --test-label -f - 'Seeds 2026'
# Changing archives.
cp small.tar grow.tar
tar -rf grow.tar --owner=0 --group=0 --numeric-owner --mtime=@0 proj/logs/lend.log
tar -tf grow.tar
tar -Af grow.tar ustar.tar
tar -tf grow.tar
tar --delete -f grow.tar proj/README
tar -tf grow.tar
tar -f grow.tar --delete --wildcards 'proj/doc*'
tar -tf grow.tar
tar --list -f grow.tar --occurrence=1 proj/logs/lend.log
cat small.tar small.tar > twice.tar
tar -tf twice.tar
tar -itf twice.tar
# Extracting.
mkdir out
tar -xf proj.tar -C out
find out -type f | sort
tar -xf proj.tar -C out --strip-components=2 proj/src
ls out
tar -xf proj.tar -C out --transform='s,proj/doc/,manual/,' proj/doc
find out/manual | sort
tar -xvf small.tar -C out --one-top-level=bundle
tar -xOf proj.tar proj/doc/guide.txt
tar -xOf proj.tar --wildcards '*.h' '*/lend.c'
tar -xOf proj.tar --no-wildcards 'proj/src/*.c'
tar -tf proj.tar --wildcards --ignore-case 'PROJ/SRC/L*'
tar -tf proj.tar --no-anchored lend.c
tar -tf proj.tar --anchored --wildcards 'proj/s*'
cp proj/README out/proj/README.keep
tar -xkf proj.tar -C out proj/README
tar -xf proj.tar -C out --skip-old-files proj/README
tar -xf proj.tar -C out --keep-newer-files proj/README
tar -xf proj.tar -C out --overwrite proj/doc/guide.txt
tar -xf proj.tar -C out -m --no-same-owner --no-same-permissions proj/src/lend.h
tar -xpf proj.tar -C out --delay-directory-restore proj/logs
tar -xf proj.tar -C out --exclude='*.c' --exclude='*.h' --show-omitted-dirs
tar --compare -f moved.tar
tar -xf proj.tar -C out --index-file=index.txt -v proj/doc
cat index.txt
tar -tf proj.tar --checkpoint=2 --checkpoint-action=echo='at %u'
mkdir links
ln -s ../proj/README links/readme
touch -h -d '2026-07-01 12:00:00' links/readme
ln proj/doc/guide.txt links/guide
touch -d '2026-05-01 12:00:00' links
tar -cf links.tar --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 links proj/doc/guide.txt
tar -tvf links.tar --numeric-owner
tar -cf deref.tar -h --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 links/readme
tar -tvf deref.tar --numeric-owner
tar -cf hard.tar --hard-dereference --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 links/guide proj/doc/guide.txt
tar -tvf hard.tar --numeric-owner
tar -cf - --sort=name --owner=0 --group=0 --numeric-owner --newer-mtime=2026-06-01 proj links | tar -tf -
# Bytes with dd.
dd if=records.txt of=head.dat bs=16 count=3 status=none
cat head.dat
dd if=records.txt bs=10 skip=2 count=2 status=noxfer
dd if=records.txt ibs=7 obs=5 count=3 status=none
dd if=records.txt conv=ucase,swab count=1 bs=24 status=none
dd if=fixed.dat cbs=8 conv=unblock status=none
dd if=records.txt cbs=12 conv=block count=1 bs=60 status=none | od -c | head -n 3
dd if=records.txt conv=lcase,sync bs=50 count=1 status=none | od -c | tail -n 2
cp records.txt patched.txt
dd of=patched.txt seek=1 bs=6 count=1 conv=notrunc status=none < head.dat
head -n 2 patched.txt
dd if=records.txt iflag=skip_bytes,count_bytes skip=5 count=13 status=none
dd if=head.dat of=patched.txt oflag=append conv=notrunc status=none
tail -c 20 patched.txt
dd if=missing.dat of=x.dat status=none
# Strings, sizes, and sums.
strings blob.bin
strings -n 8 blob.bin
strings -t x blob.bin
strings -t d -n 10 blob.bin
strings -o blob.bin | head -n 2
strings -a -5 blob.bin | tail -n 2
strings -e l blob.bin
strings -f -n 12 blob.bin records.txt | head -n 3
strings -w -n 20 blob.bin
strings -s '|' -n 6 blob.bin
cp records.txt sized.txt
truncate -s 100 sized.txt
wc -c sized.txt
truncate -s +28 sized.txt
truncate -s -8 sized.txt
truncate -s '<120' sized.txt
truncate -s '%64' sized.txt
truncate -s '/50' sized.txt
wc -c sized.txt
truncate -r blob.bin sized.txt
wc -c sized.txt blob.bin
truncate -c -s 10 none.txt
truncate -s 0 head.dat
ls none.txt head.dat
sum records.txt
sum -r records.txt blob.bin
sum -s records.txt blob.bin
# Heads, tails, and text views.
head -c 30 records.txt
head -c -200 records.txt | tail -n 2
head -v -n 1 records.txt fixed.dat
head -q -n 1 records.txt proj/README
tr '\n' '\0' < records.txt | head -z -n 2 | tr '\0' '\n'
tail -c 25 records.txt
tail -c +200 records.txt | head -n 2
tail -n +22 records.txt
tail -v -n 1 records.txt
tail -q -n 1 records.txt proj/README
tr '\n' '\0' < records.txt | tail -z -n 1 | tr '\0' '\n'
cat -E mixed.txt
cat -T mixed.txt
cat -v mixed.txt
cat -e mixed.txt
cat -t mixed.txt
cat -u -s pages.txt
tac -s %% verses.txt
tac -b -s %% verses.txt
tac -r -s 'fish%*' verses.txt
nl pages.txt
nl -h a -f a -b a pages.txt
nl -d ':' pages.txt | head -n 3
nl -i 5 -v 100 -l 2 -b a records.txt | tail -n 3
nl -p -b t pages.txt
cut -b 1-5 records.txt | head -n 3
cut -b 2,4 -n records.txt | head -n 2
cut --complement -c 1-6 records.txt | head -n 3
cut -d' ' -f2 --output-delimiter=: -s records.txt | head -n 2
cut -d: -f1 -s mixed.txt
tr '\n' '\0' < records.txt | cut -z -c 1-5 | tr '\0' ' '
tr -t 'abcdef' 'XY' < records.txt | head -n 3
wc -m -c mixed.txt
wc -L records.txt mixed.txt
wc --total=only -l records.txt mixed.txt
wc --total=never -w records.txt mixed.txt
tr '\n' '\0' < list.txt | head -c 28 > names0
wc --files0-from=names0
tee copy1.txt copy2.txt < proj/doc/guide.txt
tee -a copy1.txt < proj/README
wc -l copy1.txt copy2.txt
tee -p copy3.txt < proj/README | head -n 1
