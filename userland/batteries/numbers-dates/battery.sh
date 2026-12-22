#!/bin/sh
# battery: numbers-dates. Times, sizes, and numbers are written in many formats
# (date, numfmt, printf, seq, expr, factor, bc), bytes are dumped with od,
# encoded and decoded, converted between character sets with iconv, and
# checked with each checksum family.
# Run by userland/battery (see userland/batteries/README.md), one line a step.
# locale: C.UTF-8
# commands:
#   b2sum
#   base32
#   base64
#   basenc
#   bc
#   cat
#   cksum
#   cmp
#   cut
#   date
#   env
#   expr
#   factor
#   head
#   iconv
#   numfmt
#   od
#   printf
#   sed
#   seq
#   sha1sum
#   sha224sum
#   sha256sum
#   sha384sum
#   sha512sum
#   tail
#   tr
#   wc
# end
# Dates, always in UTC.
date -d @0
date -u -d @1767225600 '+%Y-%m-%d %H:%M:%S %Z'
date -d '2026-03-01 09:30' '+%A %d %B %Y, week %V, day %j'
date -d '2024-02-29 +1 year' +%F
date -d '2026-01-31 +1 month' +%F
date -d '2026-03-08 14:15:16' '+%s %u %w %y %e %k %l %p %I %M %S %N'
date -d '2026-12-24' '+%a %b %-d %_m %^a %#B %G-W%V %C %D %T %R %h %n%t|'
date -d '2026-07-04 12:00 +0200' -I
date -d '2026-07-04 12:00' -Iseconds
date -d '2026-07-04 12:00:05.25' --iso-8601=ns
date -d '2026-07-04 12:00' -R
date -d '2026-07-04 12:00' --rfc-3339=seconds
date -d '2026-07-04 12:00' --rfc-3339=date
date -d '1999-12-31 23:59:59 +1 second' -u
date -d 'tomorrow' -d '2026-05-05' +%F
date -d '2026-05-05 next friday' +%F
date -d '2026-05-05 3 weeks ago' +%F
date -d 'TZ="Asia/Tokyo" 2026-05-05 09:00' '+%F %R %z'
date -f dates.txt +%F
date -r stamps.txt '+%F %T'
date -u -r dates.txt +%s
date --debug -d '2026-02-30' +%F
date -d @2147483647 '+%c'
date -d @-86400 +%F
sed 's/^/@/' stamps.txt | date -f - '+%Y %j'
# Numbers as text.
numfmt --to=si 1000 1500000 2000000000
numfmt --to=iec 1024 1536000 1073741824
numfmt --to=iec-i --suffix=B 1023 1024 5000000000
numfmt --from=si 1K 1.5M 2G
numfmt --from=iec 1K 1.5M 2G
numfmt --from=iec-i 2Gi 1Ki
numfmt --from=auto < sizes.txt
numfmt --to=si --padding=8 1 12 1234 123456
numfmt --to=si --padding=-8 1234 | cat -A
numfmt --format='%08.2f' 3.14159 2.5
numfmt --format='[%10f]' --to=si 12345
numfmt --format='%-10f|' 42
numfmt -d, --header --field=2 --to=iec < readings.txt
numfmt -d, --header --field=2,3 --to=si --round=up < readings.txt
numfmt --to=si --round=down 1999 2999
numfmt --to=si --round=towards-zero -- -1999
numfmt --to=si --round=nearest 1450 1550
numfmt --invalid=warn < raw.txt
numfmt --invalid=ignore < raw.txt
numfmt --invalid=fail < raw.txt
numfmt --from-unit=1024 --to=iec 1 2048
numfmt --to-unit=1000 --to=si 2000000
numfmt --grouping 1234567
tr '\n' '\0' < sizes.txt | numfmt -z --from=auto | tr '\0' '\n'
numfmt --debug --to=si 999 2>&1
# printf, seq, expr, and factor.
env printf '%d|%5d|%-5d|%05d|%+d\n' 42 42 42 42 42
env printf '%.3f|%10.2f|%-10.1f|%e|%g|%G\n' 3.14159 2.5 7 1234.5 0.0001 1e20
env printf '%x %X %o %#x %#o %c%c\n' 255 255 8 255 8 A BC
env printf '%s=%q\n' key 'a b$c'
env printf '%b' 'tab\there\nnew line\0' | od -c
env printf '%*d|%.*s|\n' 6 7 3 abcdef
env printf '\u00e9\U0001F600 \x41\101\n'
env printf '%s %s\n' one two three
env printf '%d\n' 0x1F 010 "'A" 12abc
env printf '%5s|%-5s|%.2s\n' é é éé
seq 5
seq 2 3 14
seq 10 -2 1
seq -w 8 11
seq -s, 4
seq -f 'item%03g' 3
seq -f '%.2f' 0 0.25 1
seq 1e2 50 3e2
expr 7 + 5 \* 3
expr 17 / 5 % 3
expr 9 - 12
expr 3 \< 10
expr abc \< abd
expr 10 \>= 10 \& 0 \| 5
expr 4 = 4.0
expr 4 != 5
expr length 'mixed bag'
expr substr breenix 3 4
expr index wonderland dnr
expr match pumpkin 'pum\(.*\)'
expr 2026-03-08 : '\([0-9]*\)-\([0-9]*\)'
expr pumpkin : '.*k'
expr '' \| 0
expr 1 / 0
factor 360 1001 65536
factor -h 360 65536 1001
factor < primes.txt
factor 18446744073709551615
# bc.
bc -q calc.bc
bc -l trig.bc
bc -s ext.bc
bc -w ext.bc
bc -l -q trig.bc calc.bc | tail -n 4
# od.
od -c blob.bin | head -n 4
od -A x -t x1z -v blob.bin
od -A d -t d2 -N 16 blob.bin
od -A o -t o1 -j 48 -N 16 blob.bin
od -A n -t u4 --endian=big -N 16 blob.bin
od -A n -t x2 --endian=little -N 8 blob.bin
od -a -N 20 -j 40 blob.bin
od -b -N 8 blob.bin
od -d -N 8 blob.bin
od -x -N 8 blob.bin
od -o -N 8 blob.bin
od -s -N 8 blob.bin
od -i -N 8 blob.bin
od -l -N 16 blob.bin
od -f -N 8 -j 48 blob.bin
od -w4 -t x1 -N 12 blob.bin
env printf 'name\0value=42\0x\0tail' > strings.bin
od -A d -S 3 strings.bin
od --traditional -c blob.bin +60 | head -n 2
od -t c plain.txt
# Encodings.
base64 plain.txt
base64 -w 20 plain.txt
base64 plain.txt | base64 -d | cmp - plain.txt
base64 -i -d < raw.txt | od -A n -t x1
base32 -w 0 words.txt
base32 words.txt | base32 -d
basenc --base16 words.txt
basenc --base2msbf -w 32 words.txt
basenc --base2lsbf -w 0 words.txt | cut -c 1-24
basenc --base32hex words.txt
basenc --base64url blob.bin
head -c 20 plain.txt | basenc --z85
head -c 20 plain.txt | basenc --z85 | basenc --z85 -d
basenc --base16 -d < words.txt | od -c
basenc --base64url blob.bin | basenc --base64url -d | cmp - blob.bin
basenc --base16 -i -d plain.txt | od -A n -t x1
iconv -f ISO-8859-1 -t UTF-8 latin1.txt
iconv -f UTF-8 -t ISO-8859-1 plain.txt
iconv -c -f UTF-8 -t ISO-8859-1 plain.txt | od -c | head -n 3
iconv -f UTF-8 -t UTF-16LE words.txt | od -A n -t x1
iconv -f UTF-8 -t UTF-16 words.txt | od -A n -t x1 | head -n 1
iconv -f UTF-8 -t ASCII//TRANSLIT plain.txt
iconv -f UTF-8 -t UTF-8 mixed.bin
iconv -c -f UTF-8 -t UTF-8 mixed.bin
iconv -s -c -f UTF-8 -t ASCII mixed.bin
iconv -f UTF-8 -t UTF-32BE -o words.utf32 words.txt
iconv -f UTF-32BE -t UTF-8 words.utf32
iconv -f latin1 -t utf8 latin1.txt plain.txt | wc -l
iconv -f NOSUCH -t UTF-8 words.txt
# Checksums.
cksum words.txt plain.txt
cksum -a crc words.txt
cksum -a sysv words.txt
cksum -a bsd words.txt
cksum -a md5 words.txt
cksum -a sha256 --untagged words.txt plain.txt
cksum -a blake2b -l 128 words.txt
cksum -a sha512 --base64 words.txt
cksum -a sha1 --raw words.txt | od -A n -t x1
cksum -a sha256 words.txt plain.txt blob.bin > SUMS
cksum -c SUMS
cksum -a sha256 --check --quiet SUMS
cksum -z -a md5 words.txt | tr '\0' '\n'
sha1sum words.txt plain.txt
sha224sum words.txt
sha384sum --tag words.txt
sha512sum -z words.txt | od -c | tail -n 2
sha256sum -b blob.bin
sha256sum blob.bin words.txt > SHA256SUMS
sha256sum -c --status SHA256SUMS
sed '1s/^./0/' SHA256SUMS > BAD
sha256sum -c BAD
sha256sum -c --quiet --ignore-missing BAD
sha1sum -c --strict -w SHA256SUMS
b2sum words.txt
b2sum -l 256 --tag words.txt plain.txt
b2sum -l 160 words.txt > B2SUMS
b2sum -l 160 -c B2SUMS
b2sum --check --warn SHA256SUMS
b2sum -t plain.txt | cut -c 1-16
