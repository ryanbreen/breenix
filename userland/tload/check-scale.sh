#!/bin/sh
# Check two samples in the Linux capture image. A tick is '-' or '='
# depending on the measured load. Non-tick rows can contain '*' or space.
set -eu
frame=$(timeout --foreground 3 "$1" -s 2 -d 1 || test "$?" = 124)
printf '%s' "$frame" | grep -Eq '\[23;1H[-=][-=]'
printf '%s' "$frame" | grep -Eq '\[22;1H[ *]'
