#!/bin/sh
# battery: compare-merge. Two releases of a small source tree are compared with
# diff in each output format and over whole trees, bytes with cmp, three
# versions merged with diff3 and shown side by side with sdiff, sorted sets
# with comm, files split and put back, and orders found with tsort and shuf.
# Run by userland/battery (see userland/batteries/README.md), one line a step.
# locale: C
# commands:
#   cat
#   cmp
#   comm
#   csplit
#   diff
#   diff3
#   head
#   ls
#   od
#   sdiff
#   sed
#   shuf
#   sort
#   split
#   tail
#   tr
#   tsort
#   wc
# end
# Two releases of a small tree, compared file by file.
diff v1/src/main.c v2/src/main.c
diff --normal v1/README v2/README
diff -u v1/src/main.c v2/src/main.c
diff -U 1 v1/README v2/README
diff -c v1/Makefile v2/Makefile
diff -C 0 v1/README v2/README
diff -u -p v1/src/main.c v2/src/main.c
diff -u -F '^static' v1/src/main.c v2/src/main.c
diff -u -L old/README -L new/README v1/README v2/README
diff -e v1/README v2/README
diff -f v1/README v2/README
diff -n v1/src/main.c v2/src/main.c
diff -y -W 60 v1/README v2/README
diff -y -W 70 --suppress-common-lines v1/src/main.c v2/src/main.c
diff -y -W 50 --left-column v1/Makefile v2/Makefile
diff -t -u v1/Makefile v2/Makefile
diff -T v1/Makefile v2/Makefile
diff -u --tabsize=4 -t v1/notes.txt v2/notes.txt
diff -q v1/README v2/README
diff -s v1/same.txt v2/same.txt
diff v1/logo.bin v2/logo.bin
diff -a v1/logo.bin v2/logo.bin | od -c | head -n 3
diff --binary -q v1/logo.bin v2/logo.bin
# Whitespace and case.
diff v1/notes.txt v2/notes.txt
diff -i v1/notes.txt v2/notes.txt
diff -b v1/notes.txt v2/notes.txt
diff -w v1/notes.txt v2/notes.txt
diff -w -B v1/notes.txt v2/notes.txt
diff -i -w -B v1/notes.txt v2/notes.txt
diff -Z -i -b v1/notes.txt v2/notes.txt
diff -E -i -b v1/notes.txt v2/notes.txt
diff -I '^#include' v1/src/main.c v2/src/main.c
diff -u --suppress-blank-empty v1/notes.txt v2/notes.txt
tr '\n' '\r' < v1/README | sed 's/\r/\r\n/g' > crlf.txt
diff -q crlf.txt v1/README
diff --strip-trailing-cr crlf.txt v1/README
# Whole trees.
diff -r v1 v2
diff -r -q v1 v2
diff -r -N -u v1/README v2/README
diff -r -N -q v1 v2
diff -r -P -q v1 v2
diff -r -q -x '*.bin' -x '*.txt' v1 v2
diff -r -q -X excludes.txt v1 v2
diff -r -q -S README v1 v2
diff -r -s -q v1 v2
diff --from-file=v1/README v2/README v1/README
diff --to-file=v2/Makefile v1/Makefile v2/Makefile
diff -r -u -N --label=a --label=b v1/TODO v2/TODO
diff -u -d v1/src/main.c v2/src/main.c | wc -l
diff -u -H v1/src/main.c v2/src/main.c | tail -n 3
diff --horizon-lines=2 -u v1/README v2/README | wc -l
diff --no-dereference -q v1/README v2/README
# Formats and conditionals.
diff -D NEW v1/README v2/README
diff --old-group-format='-%<' --new-group-format='+%>' --unchanged-group-format='' v1/README v2/README
diff --changed-group-format='[%<|%>]' --unchanged-group-format='%=' v1/Makefile v2/Makefile
diff --line-format='%L' v1/TODO v1/same.txt
diff --old-line-format='< %l%c'\''\012'\''' --new-line-format='> %l%c'\''\012'\''' --unchanged-line-format='  %l%c'\''\012'\''' v1/README v2/README
diff --unchanged-line-format='' --new-line-format='%dn: %L' --old-line-format='' v1/src/main.c v2/src/main.c
diff -l v1/README v2/README | sed -n '5,12p'
# cmp.
cmp v1/logo.bin v2/logo.bin
cmp -l v1/logo.bin v2/logo.bin
cmp -b v1/logo.bin v2/logo.bin
cmp -c v1/README v2/README
cmp -i 4 v1/README v2/README
cmp -i 4:5 v1/README v2/README
cmp -n 25 v1/README v2/README
cmp -s v1/same.txt v2/same.txt
cmp -s v1/README v2/README
cmp v1/README v2/README
cmp v1/TODO v1/same.txt
cmp v1/README missing.txt
# Three ways.
diff3 mine.txt base.txt yours.txt
diff3 -m mine.txt base.txt yours.txt
diff3 -m clash.txt base.txt mine.txt
diff3 -m -L clash -L base -L mine clash.txt base.txt mine.txt
diff3 -e mine.txt base.txt yours.txt
diff3 -E clash.txt base.txt mine.txt
diff3 -x clash.txt base.txt mine.txt
diff3 -X clash.txt base.txt mine.txt
diff3 -3 mine.txt base.txt yours.txt
diff3 -A clash.txt base.txt mine.txt
diff3 -i -e mine.txt base.txt yours.txt
diff3 -T mine.txt base.txt yours.txt
diff3 -a -m mine.txt base.txt yours.txt > merged.txt
diff -u --label merged --label mine merged.txt mine.txt
diff3 --strip-trailing-cr -m mine.txt base.txt yours.txt | wc -l
# Side by side.
sdiff left.txt right.txt
sdiff -s left.txt right.txt
sdiff -l -w 40 left.txt right.txt
sdiff -w 30 -t v1/Makefile v2/Makefile
sdiff -i -b -w 50 v1/notes.txt v2/notes.txt
sdiff -W -B -w 50 v1/notes.txt v2/notes.txt
sdiff -Z -E -w 50 v1/notes.txt v2/notes.txt
sdiff -I '^#' -s -w 72 v1/src/main.c v2/src/main.c
sdiff -d -s -w 60 left.txt right.txt
sdiff -H -a -s -w 60 left.txt right.txt
sdiff --strip-trailing-cr -s crlf.txt v1/README
sdiff --tabsize=4 -t -w 40 v1/Makefile v2/Makefile
# Sorted sets.
sort names-a.txt > a.sorted
sort names-b.txt > b.sorted
comm a.sorted b.sorted
comm -12 a.sorted b.sorted
comm -3 --output-delimiter='|' a.sorted b.sorted
comm --total a.sorted b.sorted
comm --check-order -3 deps.txt names-a.txt
comm --nocheck-order -13 names-b.txt names-a.txt
tr '\n' '\0' < a.sorted > a.z
tr '\n' '\0' < b.sorted > b.z
comm -z -12 a.z b.z | tr '\0' '\n'
# Splitting.
split -l 12 numbers.txt part-
ls part-*
split -l 15 -d -a 3 --additional-suffix=.txt numbers.txt num-
wc -l num-*
split -n 4 numbers.txt even-
wc -c even-*
split -n l/3 numbers.txt lines-
head -n 1 lines-aa lines-ab lines-ac
split -n r/3 numbers.txt rr-
cat rr-ab
split -b 20 -x numbers.txt hex-
ls hex-*
split -C 30 numbers.txt cap-
wc -c cap-aa cap-ab
split -n 50 -e deck.txt empty-
ls empty-* | wc -l
split -t ',' -l 2 chapters.txt comma-
split --verbose -l 20 numbers.txt v-
split -l 10 -n 2 numbers.txt both-
csplit -s chapters.txt '/^Chapter/' '{*}'
ls xx*
csplit -f ch -n 3 -b '%02d.part' chapters.txt '/^Chapter 3/' '/^Chapter 5/'
cat ch00.part
csplit -s -z -f z chapters.txt '/^Chapter/' '{*}'
ls z*
csplit -s --suppress-matched -f sm chapters.txt '/^Chapter/' '{*}'
cat sm03
csplit -k -f k chapters.txt '/^Chapter/' '{9}'
ls k*
csplit -s -f n chapters.txt 5 '%^Chapter 4%' '/line 4.3/+1'
head -n 2 n00 n01 n02
# Order and chance.
tsort deps.txt
tsort cycle.txt
shuf --random-source=seed.bin -n 5 deck.txt
shuf --random-source=seed.bin deck.txt | head -n 3
shuf --random-source=seed.bin -i 1-10
shuf --random-source=seed.bin -e red green blue amber
shuf --random-source=seed.bin -r -n 6 -e heads tails
shuf --random-source=seed.bin -n 3 -o hand.txt deck.txt
cat hand.txt
tr '\n' '\0' < names-a.txt | shuf -z --random-source=seed.bin | tr '\0' '\n'
shuf -n 0 deck.txt
shuf -i 5-5
