cp -a /fixture/. . || exit 125
# Rotate each original word exactly once. The marker follows the executable.
decode=no
for word do
    shift
    if [ "$decode" = no ]; then
        if [ "$word" = --bcapture-args ]; then
            decode=moves
            continue
        fi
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
exec /usr/bin/env -i "$@"
