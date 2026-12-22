#!/bin/sh
# battery: report-generator. A sales table, a web log, and meeting notes become
# a report: sorted and grouped, totalled with awk, searched with heavier regular
# expressions, edited with sed, joined, and set in columns and pages.
# Run by userland/battery (see userland/batteries/README.md), one line a step.
# locale: C
# commands:
#   awk
#   cat
#   column
#   cp
#   cut
#   fmt
#   fold
#   grep
#   head
#   join
#   nl
#   paste
#   pr
#   sed
#   sort
#   tail
#   tr
#   uniq
#   wc
# end
# The sales table: shape and sort keys.
head -n 1 sales.csv | tr ',' '\n' | nl
tail -n +2 sales.csv > rows.csv
sort -t, -k3,3 -k4,4nr rows.csv | head -n 8
sort -t, -k2,2 -k1,1r rows.csv -o by-rep.csv
sort -t, -s -k3,3 rows.csv | cut -d, -f3 | uniq -c
sort -t, -k5,5g -k3,3 -u rows.csv | cut -d, -f3,5
sort -t, -c rows.csv
sort -t, -C -k1,1 by-rep.csv
sort -t, -k1.6,1.7n -k1.9,1.10n rows.csv | head -n 4
sort -t, -m -k2,2 by-rep.csv by-rep.csv | wc -l
sort -M -k1,1 months.txt
sort -V versions.txt
sort -h sizes.txt
sort -rh sizes.txt | head -n 3
sort -g numbers.txt
sort -n numbers.txt
sort -f words.txt
sort -d words.txt
sort -b words.txt | head -n 4
sort -f -u words.txt
tr '\n' '\0' < versions.txt | sort -z -V | tr '\0' ' '
sort -t, -k4,4n -k2 --debug rows.csv | head -n 6
# Totals with awk.
awk -f summary.awk sales.csv
awk -F, 'NR > 1 { s[$2] += $4 } END { for (r in s) print r, s[r] }' sales.csv | sort -k2,2nr -k1,1
awk -F, -v OFS=';' 'NR > 1 && $3 ~ /^s/ { $5 = sprintf("%.1f", $5 * 1.1); print $1, $3, $5 }' sales.csv | head -n 5
awk -F, 'NR > 1 { n[$3]++; u[$3] += $4 } END { for (p in n) printf "%-8s %3d %6.2f\n", p, n[p], u[p] / n[p] }' sales.csv | sort
awk 'BEGIN { while ((getline line < "reps.txt") > 0) { split(line, f, " "); name[f[1]] = f[2] } } { print $0, name[$2] }' FS=, OFS=, rows.csv | head -n 5
awk '{ gsub(/[aeiou]/, "_"); print NR ": " $0 }' words.txt
awk -F'"' '{ print $2 }' access.log | awk '{ print $2 }' | sort | uniq -c | sort -k1,1nr -k2
awk '$9 >= 300 { c[$9]++ } END { for (k in c) print k, c[k] }' access.log | sort
awk '{ sub(/^\[/, "", $4); split($4, t, ":"); h[t[2]] += $10 } END { for (k in h) print k, h[k] }' access.log | sort -n
awk 'length($0) > 90 { print NR }' access.log | paste -s -d, -
awk 'BEGIN { printf "%5.1f%%|%-6s|%06d|%x|%o|%e\n", 12.345, "ab", 42, 255, 8, 1234.5 }'
awk -F, 'NR == 1 { print toupper($0); next } NR <= 4 { print tolower($3), length($3), substr($1, 6) }' sales.csv
awk 'NR % 2 { printf "%s ", $1; next } { print $1 }' reps.txt
# Regular expressions with grep.
grep -E '"GET /plots(/[0-9]+)? ' access.log | wc -l
grep -oE '/plots/[0-9]+' access.log | sort | uniq -c
grep -c -E '" (3|4)[0-9]{2} ' access.log
grep -n -E 'bot/[0-9.]+"$' access.log | cut -d: -f1 | paste -s -d' ' -
grep -w -i 'cherry' words.txt
grep -x 'fig' words.txt
grep -v -e '^#' -e '^_' -e '^ ' words.txt | wc -l
grep -F -f patterns.txt access.log | wc -l
grep -f patterns.txt access.log | cut -d' ' -f1,9
grep -m 3 -o 'client-[abc][0-9]*' access.log
grep -b -o 'Item [a-z]*' notes.txt
grep -A 1 -B 1 'compost' notes.txt
grep -C 1 -n 'Rents' notes.txt
grep -l 'north' reps.txt targets.txt months.txt
grep -L 'north' reps.txt targets.txt months.txt
grep -h -c 'e' reps.txt targets.txt
grep -H 'west' reps.txt targets.txt
grep -q 'surplus' notes.txt
grep -s 'x' missing.txt nothing.txt
grep -E -o '[0-9]{2}:[0-9]{2}:[0-9]{2}' access.log | sort -u | head -n 3
grep -E '^(client-a|client-c)[0-9]{3} .*" 200 [0-9]{4,} ' access.log | cut -d' ' -f1 | sort
grep -o -E '\(([A-Za-z0-9]+)\)' access.log | sort | uniq -c
grep -z -c 'March' notes.txt
grep -r -l --include='*.txt' 'west' . | sort
grep -i -E 'item (one|two)' notes.txt
# Editing with sed.
sed -f report.sed sales.csv
sed -n -E 's/^([0-9]{4})-([0-9]{2})-([0-9]{2}),(r[0-9]+),.*/\3.\2.\1 \4/p' sales.csv | head -n 4
sed -E 's/([a-z]+),([0-9]+),([0-9.]+)$/\1 x\2 @\3/' rows.csv | head -n 3
sed -n '/^> /{ s/^> //; H; } ; $ { x; s/\n/ /g; p; }' notes.txt
sed -e '/^$/d' -e 's/^ *//' notes.txt | sed -n '$='
sed '2q' months.txt
sed -n '3,+2p' versions.txt
sed -n '1~3p' reps.txt
sed '0,/banana/s//BANANA/' words.txt
sed 'y/abc/ABC/' reps.txt
sed -n 'l' months.txt
sed -s -n '$p' reps.txt targets.txt months.txt
sed '/^Item/i ----' notes.txt
sed '/Item two/a after the second item' notes.txt | tail -n 3
sed '/^>/c (quoted text removed)' notes.txt | sed -n '7,9p'
sed -n '/compost/{ =; p; }' notes.txt
sed 'N; s/\n/ + /' targets.txt
sed '$!d' access.log
sed -n -e '/south/w south.txt' -e '/east/p' reps.txt
cat south.txt
sed -z 's/\n/;/g' targets.txt
cp targets.txt targets.bak
sed -i 's/ \([0-9]*\)$/=\1/' targets.txt
sed -i.orig -e '/central/d' targets.txt
cat targets.txt targets.txt.orig
sed --posix -n '/west$/p' reps.txt
cut -d' ' -f10 access.log | sort -n | tail -n 3 | sed -E ':a; s/([0-9])([0-9]{3})($|,)/\1,\2\3/; ta'
# Joining and grouping.
sort -k1,1 reps.txt > reps.sorted
cut -d, -f2,4 rows.csv | tr ',' ' ' | sort -k1,1 > units-by-rep.txt
join reps.sorted units-by-rep.txt | head -n 6
join -a 1 -e NONE -o 1.2,2.2 reps.sorted units-by-rep.txt | tail -n 3
join -v 1 reps.sorted units-by-rep.txt
join -j 1 -o auto reps.sorted reps.sorted | head -n 2
sort -k3,3 reps.sorted > reps.by-region
sort -k1,1 targets.bak > targets.sorted
join -1 3 -2 1 reps.by-region targets.sorted | sort | head -n 5
join -1 3 -2 1 -a 2 -v 2 reps.by-region targets.sorted
join -i -t' ' -1 1 -2 1 months.txt months.txt | head -n 3
join --header -t, sales.csv sales.csv | head -n 2
join --nocheck-order -1 3 -2 1 reps.by-region targets.sorted | wc -l
cut -d' ' -f3 reps.sorted | sort | uniq -D
cut -d' ' -f3 reps.sorted | sort | uniq --group=separate
sort words.txt | uniq -i -c
uniq -f 1 -c months.txt
uniq -s 1 -w 3 -u words.txt
tr '\n' '\0' < words.txt | uniq -z -d | tr '\0' '\n'
paste -d: reps.sorted targets.sorted
paste -s -d ',\n' versions.txt
tr '\n' '\0' < versions.txt | paste -z -s -d + - | tr '\0' '\n'
# Columns and pages.
column -t -s, sales.csv | head -n 4
column -t -s, -o ' | ' -N DATE,REP,ITEM,N,PRICE sales.csv | tail -n 3
column -t -s, -R 4,5 -d -N date,rep,item,n,price sales.csv | head -n 3
column -t -s, -H 1 -O 3,2 -N date,rep,item,n,price sales.csv | head -n 3
column -J -s' ' -N id,name,region -n reps reps.sorted | head -n 6
column -t -e -L words.txt
column -x -c 50 versions.txt
column -c 40 reps.sorted
fold -w 30 -s notes.txt | head -n 6
fold -b -w 20 access.log | head -n 3
fold -s -w 8 months.txt
fmt -w 50 notes.txt
fmt -s -w 40 notes.txt | head -n 5
fmt -u -w 72 notes.txt | head -n 3
fmt -p '> ' -w 40 notes.txt | sed -n '7,12p'
fmt -t -w 50 notes.txt | tail -n 4
fmt -c -w 45 notes.txt | tail -n 6
fmt -g 30 -w 40 notes.txt | head -n 4
fmt -35 reps.sorted
pr -t -2 -w 60 reps.sorted
pr -h 'Reps' -l 20 -n reps.txt
pr -m -t -w 50 reps.sorted targets.sorted
pr -t -d -o 4 months.txt
pr -t -a -3 -s'|' versions.txt
pr -t --columns=2 -W 40 -J sizes.txt
pr -t -N 10 -n: months.txt
pr -D '%Y/%m/%d' -l 15 -h Sizes sizes.txt
pr -T -e8 -i8 -l 20 notes.txt | head -n 6
pr -F -h Months months.txt | head -n 4
pr -t -v sizes.txt | head -n 2
pr --pages=2:3 -l 15 -h Notes notes.txt | head -n 6
