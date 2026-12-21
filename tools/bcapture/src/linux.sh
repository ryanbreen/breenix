set -eu
case "$1" in
    groupmems|faillog)
        if [ -x "/opt/records/$1" ]; then
            printf '/opt/records/%s\t' "$1"
            if [ "$1" = groupmems ]; then cat /opt/records/shadow-version
            else grep '^login ' /opt/records/versions; fi
            exit
        fi ;;
    klogd) printf '/opt/records/klogd\tsysklogd 1.5.1-r5\n'; exit ;;
    crond) set -- cron ;;
    tftpd) set -- in.tftpd ;;
    last|lastb|lastlog|mesg|utmpdump|write|runlevel|init|shutdown|halt|reboot|poweroff)
        if [ -x "/opt/records/$1" ]; then
            package=util-linux
            if [ "$1" = lastlog ]; then package=login; fi
            if [ "$1" = write ]; then package=bsdextrautils; fi
            case "$1" in runlevel|init|shutdown|halt|reboot|poweroff) package=sysvinit-core ;; esac
            printf '/opt/records/%s\t' "$1"
            grep "^$package " /opt/records/versions
            exit
        fi ;;
esac
path=/usr/bin/$1
if [ "$1" = ipcalc ]; then path=/usr/bin/ipcalc-ng; fi
if [ "$1" = updatedb ]; then path=/usr/bin/updatedb.findutils; fi
if [ "$1" = rename ] && [ -x /usr/bin/rename.ul ]; then path=/usr/bin/rename.ul; fi
if [ ! -x "$path" ]; then path=/usr/sbin/$1; fi
case "$1" in
    sa1|sa2|sadc) path=/usr/libexec/sysstat/$1 ;;
esac
test -f "$path" && test -x "$path" || exit 125
# Debian alternatives (vi, ex, view) are owned at their destination.
# Invoke the original path below so the program still sees its alias.
owner=$(dpkg-query -S "$path" 2>/dev/null) || owner=$(dpkg-query -S "$(readlink -f "$path")")
printf '%s\t' "$path"
dpkg-query -W -f='${Package} ${Version}\n' "${owner%%:*}"
