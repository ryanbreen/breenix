#!/bin/sh
# battery: text-pipeline. A staff table, a server log, a poem, and word and
# size lists pass through the text tools; later steps read earlier outputs.
# Run by userland/battery (see userland/batteries/README.md), one line a step.
# locale: C
# commands:
#   awk
#   base64
#   cat
#   cksum
#   cmp
#   column
#   comm
#   csplit
#   cut
#   diff
#   expand
#   expr
#   factor
#   fmt
#   fold
#   grep
#   head
#   join
#   md5sum
#   nl
#   numfmt
#   od
#   paste
#   pr
#   rev
#   sed
#   seq
#   sha256sum
#   sort
#   split
#   tac
#   tail
#   tee
#   tr
#   tsort
#   unexpand
#   uniq
#   wc
# end
# The staff table.
head -n 1 people.csv > header.csv
tail -n +2 people.csv > rows.csv
wc -l rows.csv
cut -d, -f2,3 rows.csv | head -5
cut -d , -f 3 rows.csv | sort | uniq -c
sort -t, -k5,5nr -k2,2 rows.csv > by-salary.csv
head -n 3 by-salary.csv
sort -t, -k3,3 -k1,1n rows.csv | cut -d, -f1,3 > by-dept.csv
cat -n by-dept.csv
awk -F, '{ total[$3] += $5; count[$3]++ } END { for (d in total) printf "%s %d %.1f\n", d, total[d], total[d] / count[d] }' rows.csv | sort > dept-stats.txt
cat dept-stats.txt
awk -F, -v floor=7000 '$5 >= floor { print $2 }' rows.csv > well-paid.txt
wc -l well-paid.txt
grep -c ',eng,' rows.csv
grep -n 'Oslo' rows.csv | cut -d: -f1 | paste -s -d' ' -
grep -v -e ',sales,' -e ',hr,' rows.csv | cut -d, -f2 > tech.txt
sed -n '2,4p' tech.txt
sed -e 's/,/\t/g' rows.csv > rows.tsv
cut -f 4 rows.tsv | sort -u
expand -t 16 rows.tsv | head -3
unexpand -a -t 8 rows.tsv | od -c | head -4
tr ',' ':' < rows.csv | sort -t: -k6 | head -4
tr 'a-z' 'A-Z' < header.csv
tr -d '0-9' < rows.csv | tr -s '-' | head -3
cut -d, -f1,2 rows.csv | sort -t, -k1,1 > names.csv
cut -d, -f1,4 rows.csv | sort -t, -k1,1 > cities.csv
join -t, names.csv cities.csv > joined.csv
join -t , -1 1 -2 1 -o 1.2,2.2 names.csv cities.csv | tail -n 4
paste -d'|' names.csv cities.csv | head -3
awk -F, 'NR % 2 == 0' rows.csv | cut -d, -f1 > even.txt
cut -d, -f1 rows.csv | comm -23 - even.txt > odd.txt
comm -12 even.txt odd.txt | wc -l
paste even.txt odd.txt
sort -t, -k6 rows.csv | cut -d, -f6 | cut -c1-4 | uniq -c
cut -d, -f6 rows.csv | sort -r | head -n 2
# The server log.
wc -l -w -c access.log
cut -d' ' -f1 access.log | sort | uniq -c | sort -k1,1nr -k2
awk '{ print $9 }' access.log | sort -n | uniq -c
grep -E '" (4|5)[0-9]{2} ' access.log | cut -d'"' -f2 > errors.txt
cat errors.txt
grep -o '/api/[a-z]*' access.log | sort | uniq -c
awk '{ bytes[$1] += $10 } END { for (h in bytes) print bytes[h], h }' access.log | sort -nr > bytes.txt
head -n 2 bytes.txt
sed -E 's/^([a-z]+)\.example\.test .*"([A-Z]+) ([^ ]+) .*/\1 \2 \3/' access.log > requests.txt
sort -k2,2 -k1,1 -s requests.txt | head -6
grep -F 'POST' requests.txt | cut -d' ' -f1 | sort -u
awk '$2 == "GET"' requests.txt | wc -l
cut -d'[' -f2 access.log | cut -d']' -f1 | cut -d: -f2-3 | uniq -c | tail -n 3
grep -i 'items' access.log | grep -w -c 200
sed -n '/10:05/,/10:09/p' access.log | cut -d' ' -f1
tac requests.txt | head -n 3
nl -b a -w 3 -s ') ' errors.txt
# The poem.
cat -A poem.txt | head -4
cat -s poem.txt | wc -l
cat -b poem.txt | tail -n 3
grep -c '^$' poem.txt
fold -w 20 -s poem.txt | head -6
fmt -w 40 poem.txt > poem-fmt.txt
cat poem-fmt.txt
fmt -u -w 72 poem.txt | head -3
tr -cs 'A-Za-z' '\n' < poem.txt | tr 'A-Z' 'a-z' | sort | uniq -c | sort -k1,1nr -k2 | head -8
tr -cs 'A-Za-z' '\n' < poem.txt | grep -c .
rev poem.txt | head -2
awk 'length($0) > 30 { n++ } END { print n }' poem.txt
expand -t 4 poem.txt | cut -c1-12 | head -3
sed '/^$/d' poem.txt > poem-dense.txt
wc -L poem-dense.txt
pr -2 -t -w 72 poem-dense.txt | head -5
nl -b t -n rz poem.txt | tail -n 4
csplit -s -f part poem.txt '/^$/' '{1}'
wc -l part00 part01 part02
diff poem.txt poem-dense.txt | head -5
diff -u poem.txt poem-fmt.txt | tail -n +3 | head -8
cmp poem.txt poem-dense.txt
sed 's/kettle/teapot/g' poem.txt > poem2.txt
diff -c poem.txt poem2.txt | tail -n +4
sha256sum poem.txt poem2.txt
md5sum poem.txt > poem.md5
md5sum -c poem.md5
cksum poem.txt
base64 poem-dense.txt | head -2
base64 -w 0 header.csv | base64 -d
# The word list.
sort words.txt | uniq -d
sort -f words.txt | uniq -i -c
sort -u words.txt | head -4
sort -r words.txt | uniq | tail -n 3
grep -x -i 'apple' words.txt | sort | uniq -c
tr 'a-z' 'A-Z' < words.txt | sort | uniq -u
split -l 7 words.txt chunk.
wc -l chunk.aa chunk.ab chunk.ac
cat chunk.ab chunk.ac chunk.aa | sort -c
sort words.txt > words.sorted
sort chunk.aa chunk.ab chunk.ac | cmp - words.sorted
tsort deps.txt
awk '{ print $2 }' deps.txt | sort | uniq -c | sort -k1,1nr -k2 | head -3
# The sizes.
sort -n sizes.txt | tail -n 2
numfmt --to=iec < sizes.txt
numfmt --to=si --suffix=B --padding=8 < sizes.txt | head -4
sort -n sizes.txt | numfmt --to=iec-i | paste -s -d, -
seq -w 1 3 12 | paste -s -d' ' -
seq -s: 5
factor 3221225472 999999 42
expr 9200 + 8800 + 9900
od -A d -t x1 header.csv | head -2
sort -t, -k5,5n rows.csv | tee sorted-rows.csv | tail -n 1
cat sorted-rows.csv rows.csv | sort | uniq -c | awk '$1 != 2' | wc -l
cut -d, -f2 sorted-rows.csv | sed 's/ /_/' | column -c 60
