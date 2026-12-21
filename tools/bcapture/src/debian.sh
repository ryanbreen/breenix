# The reference reader expects mandb(8)'s database. Build it only for
# manual fixtures with a Breenix whatis file, from the same page inputs.
if [ "$0" = /usr/bin/man ] && [ -f /fixture/whatis ]; then
    mkdir /tmp/pages && cd /tmp/pages || exit 125
    cp -a /fixture/. . || exit 125
    mandb -quc "$PWD" || exit 125
elif [ "$0" = /usr/bin/locate ] || [ "$0" = /usr/sbin/sendmail ] || [ "$0" = /usr/bin/chown ] ||
    [ "$(id -u)" != 0 ]; then
    # An unprivileged reader, such as a BTEST_UNPRIVILEGED case, needs an
    # owned directory for its fixtures.
    mkdir /tmp/index && cd /tmp/index || exit 125
    cp -a /fixture/. . || exit 125
else
    cp -a /fixture/. . || exit 125
fi
# Rotate each original word exactly once. The marker follows the executable.
decode=no
closed=no
for word do
    shift
    if [ "$decode" = no ]; then
        if [ "$word" = --bcapture-env ]; then
            decode=env
            continue
        elif [ "$word" = --bcapture-closed ]; then
            closed=yes
            continue
        elif [ "$word" = --bcapture-args ]; then
            decode=moves
            continue
        fi
    elif [ "$decode" = env ]; then
        value=$(printf '%b.' "${word#*=}") || exit 125
        word="${word%%=*}=${value%.}"
        decode=no
    elif [ "$decode" = moves ]; then
        case $word in
            a) decode=yes ;;
            m) decode=from ;;
            *) exit 125 ;;
        esac
        continue
    elif [ "$decode" = from ]; then
        from=$word
        decode=to
        continue
    elif [ "$decode" = to ]; then
        to=$(printf '%b.' "$word") || exit 125
        mv -T -- "$from" "./${to%.}" || exit 125
        decode=moves
        continue
    else
        case $word in
            s*) word=${word#s} ;;
            b*) word=$(printf '%b.' "${word#b}") || exit 125
                word=${word%.} ;;
            *) exit 125 ;;
        esac
    fi
    set -- "$@" "$word"
done
# Match btest's regular input file for commands that inspect its size, and
# for ed, which treats a regular file as a script: it names the script line
# in explained errors and stops at the first error.
case $0 in
/usr/bin/wc | /usr/bin/ed | /bin/ed)
    cat > /tmp/input || exit 125
    exec < /tmp/input
    ;;
esac
# A closed-stdout case gets a read-only descriptor, as in btest and breplay:
# a write(2) to it fails with EBADF.
if [ "$closed" = yes ]; then
    exec 1< /dev/null
fi
exec /usr/bin/env -i "$@"
