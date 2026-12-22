#!/bin/sh
# battery: file-trees. A small web site is surveyed with find, stat, du, and
# ls, given fixed times, copied, moved, linked, and installed into a second
# tree, and its modes changed; later steps read what earlier steps built.
# Run by userland/battery (see userland/batteries/README.md), one line a step.
# locale: C
# commands:
#   awk
#   basename
#   chmod
#   chown
#   cp
#   cut
#   du
#   echo
#   find
#   install
#   ln
#   ls
#   mkdir
#   mktemp
#   mv
#   readlink
#   realpath
#   rmdir
#   sed
#   sort
#   stat
#   tail
#   touch
#   tr
#   wc
#   xargs
# end
# Survey the tree.
find site | sort
find site -type f -size +1k | sort
find site -type f -empty
find site -maxdepth 1 -iname 'readme*'
find site -mindepth 2 -type f -name '*.txt' | sort
find site -path '*/css/*' | sort
find site -name notes -prune -o -type f -print | sort
find site -type f -perm -u+x
find site -type f -perm 644 -name '*.js' | sort
find site -type f -regex '.*/[0-9-]*\.txt' | sort
find site -regextype posix-extended -regex '.*\.(css|js)' | sort
find site -type f -printf '%p %s %m\n' | sort
find site/notes -type f -printf '%f|%h|%y\n' | sort
find site \( -name '*.css' -o -name '*.svg' \) -type f ! -name 'print*' | sort
find site -name '*.txt' -print0 | sort -z | xargs -0 wc -l
find site/css -name '*.css' -exec wc -c {} \; | sort
find site/js -type f -execdir basename {} .js \; | sort
# Fixed times.
touch -d '2026-02-01 08:00:00' site/notes/2026-01.txt
touch -t 202512311200.30 site/notes/2025-12.txt
touch -d @1767312000 site/js/app.js
touch -r site/js/app.js site/css/main.css
touch -m -d '2026-03-15 12:00' site/index.html
touch -c site/missing.txt
touch -d '2026-01-05' site/notes/file2.txt site/notes/file10.txt
stat -c '%n %Y %y' site/notes/2026-01.txt site/notes/2025-12.txt site/js/app.js site/css/main.css
find site -type f -newer site/README | sort
find site -type f -newermt '2026-01-04' | sort
find site/notes -type f -printf '%TY-%Tm-%Td %TH:%TM %f\n' | sort
ls -t site/notes
ls -tr site/notes
ls -go --time-style=long-iso site/notes/2025-12.txt site/notes/2026-01.txt site/index.html
ls -go --full-time site/js/app.js
# ls sorting and formats.
ls -A site/notes
ls -1p site
ls -F site site/tools
ls -Sr site/data
ls -X site/css site/js
ls -v site/notes
ls -m site/notes
ls -x -w 40 site/data site/notes
ls -C -w 30 site/notes
ls -Q site/notes
ls --quoting-style=shell site/notes
ls -d site/*/
ls --group-directories-first site
ls -I '*-*' site/notes
ls --hide='file*' site/notes
ls -go --time-style=+%F -h site/data/big.txt site/data/small.csv
ls --format=commas -r site/js
# Copies.
cp -r site backup
touch -d '2026-07-01 09:00:00' backup/notes/2026-01.txt
cp -a site archive
stat -c '%n %y' archive/notes/2026-01.txt
find backup/notes archive/notes -name '2026-01.txt' -newermt '2026-06-01'
cp -p site/README notes-readme.txt
stat -c '%n %a %Y' notes-readme.txt
cp -v site/css/print.css print.css
cp -n site/css/main.css print.css
cp -b -S .orig site/css/main.css print.css
cp --backup=numbered site/README print.css
cp --backup=numbered site/README print.css
ls print.css*
cp -t backup/css site/js/app.js site/js/vendor.min.js
cp -rT site/img pictures
cp --parents site/notes/file2.txt backup
cp -l site/data/big.txt big-hard.txt
stat -c '%h %n' big-hard.txt site/data/big.txt
cp -s site/README readme-link
cp -R --preserve=mode,timestamps site/tools tools-copy
find backup archive pictures tools-copy -type f | wc -l
# Links.
ln -s ../README site/notes/readme
ln -sf index.html site/home.html
ln -sr site/data/big.txt site/notes/big
ln -sv site/about.html about-link
ln -s missing.txt site/dangling
ln site/about.html about-hard.html
ln -b about-hard.html about-copy.html
ln -n -sf site/css stylelink
ln -T -s site/js scripts
ln -s -t backup/notes ../../site/data/small.csv
find site backup -type l -printf '%p -> %l\n' | sort
find -L site -type f -name '*.txt' | sort
find site -lname '*README*'
find site -samefile site/about.html
find site -xtype l
stat -c '%N' site/notes/readme site/home.html
stat -L -c '%n %F %s' site/notes/big
find site -type f -links +1 | sort
# Paths.
realpath --relative-to=site site/css/main.css
realpath -s --relative-to=. site/notes/big
realpath --relative-to=. site/notes/big
realpath -m --relative-to=. site/nowhere/../x
realpath -e site/missing.txt
realpath -q site/a/b/c
realpath --relative-base=. site/css site/home.html
readlink -n site/home.html
readlink -f site/notes/big | sed 's|.*/work/||'
readlink -e site/dangling
readlink -m site/dangling/x | sed 's|.*/work/||'
readlink -v site/README
readlink -z site/notes/readme site/home.html | tr '\0' '\n'
# Moves.
mv -v about-copy.html about-moved.html
mv -n notes-readme.txt site/README
mv -b --suffix=.prev print.css site/css/main.css
mv --backup=numbered about-moved.html site/about.html
mv -t pictures site/css/print.css
mv -T tools-copy tools-moved
mv -u big-hard.txt site/data/big.txt
ls site site/css pictures
# Install.
install -d -m 755 public/css public/js
install -m 644 site/index.html site/README public
install -D -m 600 site/data/small.csv public/private/plots.csv
install -t public/js -m 444 site/js/app.js
install -v -m 755 site/tools/build.sh public/build
install -p -m 640 site/notes/2026-01.txt public/january.txt
stat -c '%n %a %Y' public/january.txt
stat -c '%n %a' public/build public/private/plots.csv public/js/app.js
install -b -m 644 site/about.html public/index.html
install -C -m 644 site/README public/README
ls public
# Modes.
chmod 750 public/build
chmod u+x,g-w public/index.html
chmod -R go-rwx public/private
chmod -v a=r public/README
chmod -c 750 public/build
chmod -c u+w public/README
chmod --reference=public/build public/january.txt
chmod -f 600 public/nothing.txt
chmod +t public/css
stat -c '%n %a %A' public/build public/index.html public/README public/january.txt public/css public/private/plots.csv
find public -type f -perm /u+x | sort
chown -c --reference=site/README public/index.html
chown -R -c --reference=site public/js
# Sizes.
du -b site/data/big.txt site/data/small.csv
du --apparent-size -k site/data/big.txt
du --apparent-size -h site/data/big.txt site/data/medium.log
du -c -b site/css/main.css site/js/app.js
du -b -t 1000 site/data/big.txt site/data/medium.log site/data/small.csv
du -0 -b site/css/main.css | tr '\0' '\n'
du --inodes -d 1 site | sort -k 2
du -ab site/notes | awk '$2 ~ /\.txt$/' | sort -k 2
du -b --time --time-style=+%F site/notes/2025-12.txt site/notes/2026-01.txt
# Lists through xargs.
xargs -a lists/names.txt -n 3
xargs -n 2 echo plant < lists/names.txt
xargs -I {} -a lists/names.txt echo tree: {}
xargs -E END -a lists/plots.txt
xargs -L 2 -a lists/plots.txt
xargs -a lists/dirs.txt mkdir -p
find out -type d | sort
tr '\n' '\0' < lists/names.txt | xargs -0 -n 4
xargs -d '\n' -a lists/plots.txt -n 1 | tail -n 2
xargs -r -a site/notes/empty.txt echo nothing
xargs -t -n 4 -a lists/names.txt echo
xargs -s 24 -a lists/names.txt
# Temporary names.
mktemp -u -p . XXXXXX | wc -c
mktemp -u --suffix=.txt -p . notes.XXXXXX | cut -c 1-8
mktemp -q -u bad
mktemp -d -p . | xargs rmdir
touch -d '2026-03-01 09:00:00' . site public
touch -d '2025-12-01 09:00:00' backup pictures out
find . -maxdepth 1 -type d -newer site/README | sort
