cp -a /fixture/. . || exit 125
# Docker serializes arguments as JSON. Decode escaped operands only after
# entering the container. The sentinel preserves trailing newlines.
for arg do
    shift
    case $arg in
        @octal:*) arg=$(printf '%b.' "${arg#@octal:}") || exit 125
                  arg=${arg%.} ;;
    esac
    set -- "$@" "$arg"
done
exec /usr/bin/env -i "$@"
