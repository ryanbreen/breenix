#!/bin/sh
# battery: net-edit. Pages, files, and records are fetched from the fixture
# server over HTTP, FTP, TFTP, telnet, DNS, whois, and a raw socket, edited
# with ed and ex, and sent back.
# Run by userland/battery (see userland/batteries/README.md), one line a step.
# locale: C.UTF-8
# fixture: fixture
# mask: loopback clients print the fixture address, which differs between hosts
# commands:
#   cat
#   cmp
#   curl
#   cut
#   diff
#   dig
#   ed
#   ex
#   ftp
#   grep
#   head
#   host
#   ls
#   nc
#   nslookup
#   sha256sum
#   sort
#   tail
#   tee
#   telnet
#   tftp
#   wc
#   wget
#   whois
# end
# HTTP with curl.
curl -sS http://$FIXTURE_HOST:18080/notes.txt
curl -sS -o notes.txt http://$FIXTURE_HOST:18080/notes.txt
wc -l notes.txt
curl -sS -i http://$FIXTURE_HOST:18080/todo.txt
curl -sS -I http://$FIXTURE_HOST:18080/index.html
curl -sS -D headers.txt -o index.html http://$FIXTURE_HOST:18080/
cat headers.txt
grep -c '<li>' index.html
curl -sS -w '%{http_code} %{content_type} %{size_download}\n' -o /dev/null http://$FIXTURE_HOST:18080/stock.csv
curl -sS -O http://$FIXTURE_HOST:18080/stock.csv
cut -d, -f1,3 stock.csv
curl -sS http://$FIXTURE_HOST:18080/old/notes
curl -sS -L http://$FIXTURE_HOST:18080/old/notes | head -n 3
curl -sS -L -w '%{num_redirects} %{url_effective}\n' -o /dev/null http://$FIXTURE_HOST:18080/old/notes
curl -sS http://$FIXTURE_HOST:18080/gone
curl -sS -f http://$FIXTURE_HOST:18080/gone
curl -sS -w '%{http_code}\n' http://$FIXTURE_HOST:18080/missing
curl -sS -d 'title=peas' -d 'rows=2' http://$FIXTURE_HOST:18080/notes
curl -sS -i -H 'Content-Type: application/json' --data-binary @hello.txt http://$FIXTURE_HOST:18080/notes
curl -sS -X PUT -T hello.txt -w '%{http_code}\n' http://$FIXTURE_HOST:18080/notes/7
curl -sS -X DELETE -w '%{http_code}\n' http://$FIXTURE_HOST:18080/notes/7
curl -sS http://$FIXTURE_HOST:18080/todo.txt http://$FIXTURE_HOST:18080/notes.txt | wc -l
curl -sS -r 0-15 http://$FIXTURE_HOST:18080/notes.txt
# HTTP with wget.
wget -q -O - http://$FIXTURE_HOST:18080/todo.txt
wget -q http://$FIXTURE_HOST:18080/todo.txt
wc -c todo.txt
wget -q -O fetched-notes.txt http://$FIXTURE_HOST:18080/old/notes
cmp fetched-notes.txt notes.txt
wget -q -S -O /dev/null http://$FIXTURE_HOST:18080/stock.csv
wget -q -O - http://$FIXTURE_HOST:18080/gone
wget -q --spider http://$FIXTURE_HOST:18080/index.html
wget -q --spider http://$FIXTURE_HOST:18080/missing
wget -q -O posted.json --post-data 'title=beans' http://$FIXTURE_HOST:18080/notes
cat posted.json
# Edit what came down with ed.
ed -s notes.txt < notes.ed
cat notes.txt
ed -s todo.txt < todo.ed
diff todo.txt todo-edited.txt
ed -s stock.csv < stock.ed
cat -A stock.tsv
ed -s index.html < html.ed
grep -n Garden index.html
ed -s -p '*' notes.txt < hello.txt
ed notes.txt < notes.ed
sha256sum notes.txt todo-edited.txt stock.tsv
# FTP: browse, fetch, upload, and fetch back.
ftp -n -p $FIXTURE_HOST 18021 < ftp-browse.txt
cat words.txt numbers.txt readme.txt | wc -l
sort -n numbers.txt | tail -n 3
ftp -n -p $FIXTURE_HOST 18021 < ftp-upload.txt
cmp back.txt notes.txt
curl -sS ftp://$FIXTURE_HOST:18021/
curl -sS -l ftp://$FIXTURE_HOST:18021/data/
curl -sS ftp://$FIXTURE_HOST:18021/data/words.txt
curl -sS -o fetched-back.txt ftp://$FIXTURE_HOST:18021/garden-notes.txt
cmp fetched-back.txt notes.txt
curl -sS -T stock.tsv ftp://$FIXTURE_HOST:18021/stock.tsv
curl -sS ftp://$FIXTURE_HOST:18021/stock.tsv | diff - stock.tsv
curl -sS -I ftp://$FIXTURE_HOST:18021/readme.txt
curl -sS ftp://$FIXTURE_HOST:18021/missing.txt
wget -q -O - ftp://$FIXTURE_HOST:18021/data/numbers.txt | head -n 2
# TFTP.
tftp $FIXTURE_HOST 18069 -m binary -c get readme.txt tftp-readme.txt
cmp tftp-readme.txt readme.txt
tftp $FIXTURE_HOST 18069 -m binary -c put todo-edited.txt todo-up.txt
tftp $FIXTURE_HOST 18069 -m binary -c get todo-up.txt todo-down.txt
cmp todo-down.txt todo-edited.txt
tftp $FIXTURE_HOST 18069 -m ascii -c get data/words.txt ascii-words.txt
cmp ascii-words.txt words.txt
tftp $FIXTURE_HOST 18069 -c get nothing-here.txt
curl -sS tftp://$FIXTURE_HOST:18069/data/numbers.txt | wc -l
# Telnet and raw sockets.
telnet $FIXTURE_HOST 18023
telnet $FIXTURE_HOST 18023 < hello.txt
nc $FIXTURE_HOST 18023
nc -N $FIXTURE_HOST 18099 < hello.txt
nc -N $FIXTURE_HOST 18099 < notes.txt | tee nc-out.txt
nc -z $FIXTURE_HOST 18080
nc -z $FIXTURE_HOST 1
# DNS.
dig @$FIXTURE_HOST -p 18053 +short example.test MX
dig @$FIXTURE_HOST -p 18053 +short example.test TXT
dig @$FIXTURE_HOST -p 18053 +short www.example.test TXT
dig @$FIXTURE_HOST -p 18053 +noall +answer example.test NS
dig @$FIXTURE_HOST -p 18053 +short missing.example.test MX
dig @$FIXTURE_HOST -p 18053 +noall +comments missing.example.test | grep -o 'status: [A-Z]*'
host -t MX -p 18053 example.test $FIXTURE_HOST
host -t TXT -p 18053 example.test $FIXTURE_HOST
host -t NS -p 18053 example.test $FIXTURE_HOST
host -t TXT -p 18053 www.example.test $FIXTURE_HOST
host -t MX -p 18053 missing.example.test $FIXTURE_HOST
nslookup -type=MX -port=18053 example.test $FIXTURE_HOST
nslookup -type=TXT -port=18053 example.test $FIXTURE_HOST
nslookup -type=CNAME -port=18053 www.example.test $FIXTURE_HOST
nslookup -type=MX -port=18053 missing.example.test $FIXTURE_HOST
# whois.
whois -h $FIXTURE_HOST -p 18043 example.test
whois -h $FIXTURE_HOST -p 18043 example.invalid | grep Status
whois -h $FIXTURE_HOST -p 18043 unknown.test
whois -H -h $FIXTURE_HOST -p 18043 example.test | wc -l
# ex and a last round trip.
ex -s words.txt < words.ex
cat words.txt
ex -s -c '%s/created/stored/' -c 'wq' posted.json
cat posted.json
ls -1
sha256sum back.txt fetched-back.txt todo-down.txt ascii-words.txt nc-out.txt
