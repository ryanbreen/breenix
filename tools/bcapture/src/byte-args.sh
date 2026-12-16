# The last count+1 words are the argument count and octal operands.
cp -a /fixture/. . || exit 125
# Rotate the environment, timeout and executable behind the operands.
while [ "$1" != "/usr/bin/timeout" ]; do
    set -- "$@" "$1"
    shift
done
set -- "$@" "$1" "$2" "$3" "$4" "$5"
shift 5
remaining=$1
shift
while [ "$remaining" -gt 0 ]; do
    # Keep trailing newlines through command substitution.
    word=$(printf '%b.' "$1") || exit 125
    set -- "$@" "${word%.}"
    shift
    remaining=$((remaining - 1))
done
exec /usr/bin/env -i "$@"
