#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C
df -Pk /tmp /other | /usr/bin/gawk 'NR == 2 && $4 < 3145728 {exit 1}
                                     NR == 3 && $4 < 524288 {exit 1}'
/usr/bin/gawk '/^MemAvailable:/ {ok = $2 >= 3145728} END {exit !ok}' /proc/meminfo
cat /usr/share/bcapture-versions
dpkg-query -W bash coreutils diffutils findutils gawk grep procps sed tar gzip xz-utils bzip2
