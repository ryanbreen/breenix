# What a person asks a machine first. Each answer is compared with something else that is
# true in the same machine, never with a figure written down here. Run by hand without a
# word it asks everything, and waits up to a minute for cron.
PATH=/usr/sbin:/usr/bin:/sbin:/bin
bad=0

# same WHAT SEEN TRUE
same() {
    if [ "$2" = "$3" ]; then
        echo "ok $1"
    else
        printf '%s\n  seen: %s\n  true: %s\n' "$1" "$2" "$3"
        bad=1
    fi
}

# none WHAT LIST: what is in the list should not be
none() { same "$1" "$2" ""; }

# whole WHAT COMMAND...: the command says the same of the file as of a pipe, where it cannot seek
whole() {
    name=$1 file=$2
    shift 2
    same "$name" "$("$@" "$file" 2>&1)" "$(cat "$file" | "$@" 2>&1)"
}

generated() {
    whole "tail of a file in /proc" /proc/cpuinfo tail -n 2
    whole "tail -c of a file in /proc" /proc/version tail -c 9
    whole "tac of a file in /proc" /proc/filesystems tac
    whole "head -c -5 of a file in /proc" /proc/version head -c -5
    whole "od -j of a file in /proc" /proc/version od -An -c -j 3 -N 6
    same "dd skip in a file in /proc" "$(dd if=/proc/version bs=1 skip=4 count=6 2>/dev/null)" "$(cut -c 5-10 /proc/version)"
    for size in /sys/class/block/*/size; do break; done
    whole "tail -c of a file in /sys" "$size" tail -c 3
}

devices() {
    # The first four bytes of a function's configuration are its maker and its model.
    set -- /proc/bus/pci/*/*
    same "lspci names each function" "$(lspci | wc -l)" "$#"
    same "lspci -n has the numbers" "$(lspci -n | sed 's/.* \(....\):\(....\).*/ \1 \2/' | sort)" \
        "$(for function; do od -An -tx2 -N 4 "$function"; done | sort)"
    same "nproc counts the processors" "$(nproc)" "$(grep -c '^processor' /proc/cpuinfo)"
    same "free has the memory" "$(free -k | awk '/^Mem:/ { print $2 }')" "$(awk '/^MemTotal:/ { print $2 }' /proc/meminfo)"
}

disks() {
    root=$(findmnt -n -o SOURCE /)
    same "df names the disk of /" "$(df --output=source / | tail -n 1)" "$root"
    same "the disk of / is a block device" "$(stat -L -c %F "$root" 2>&1)" "block special file"
    same "lsblk shows where it is mounted" "$(lsblk -n -o MOUNTPOINTS "$root" | grep -x /)" /
    same "mount lists each mount" "$(mount | wc -l)" "$(wc -l < /proc/self/mountinfo)"
    none "no mounts without a name" "$(mount | grep '^none ')"
    none "no mounted types that /proc/filesystems lacks" "$(cut -d ' ' -f 3 /proc/mounts | sort -u |
        while read -r kind; do grep -qw "$kind" /proc/filesystems || echo "$kind"; done)"
}

processes() {
    sleep 30 &
    child=$!
    same "a shell's one thread has its number" "$(ls "/proc/$$/task")" "$$"
    same "ps -L shows it" "$(ps -L -o lwp= -p "$child" | tr -d ' ')" "$child"
    none "no processes without a thread of their number" "$(ps -eLo pid=,lwp= |
        awk '{ all[$1]; if ($1 == $2) main[$1] } END { for (p in all) if (!(p in main)) print p }')"
    none "no threads that pstree makes of plain programs" "$(pstree -p "$$" | grep '[{]')"
    same "pstree shows the child" "$(pstree -p "$$" | grep -o "sleep($child)")" "sleep($child)"
    same "ps names process 1" "$(ps -o comm= -p 1)" "$(cat /proc/1/comm)"
    kill "$child"
}

names() {
    same "os-release has the system's name" "$(. /etc/os-release && echo "$ID")" "$(uname -s | tr A-Z a-z)"
    same "/etc/hostname is the host's name" "$(cat /etc/hostname)" "$(uname -n)"
    zone=$(readlink -f /etc/localtime)
    same "date is in the zone of /etc/localtime" "$(unset TZ; date +%Z)" "$(TZ=${zone#/usr/share/zoneinfo/} date +%Z)"
    same "a service has a port, which has its name" "$(getent services "$(getent services imaps | awk '{ print $2 }')" | awk '{ print $1 }')" imaps
    none "no empty greetings" "$(find /etc/issue /etc/motd -empty 2>&1)"
}

places() {
    # hier(7)
    none "no missing places" "$(for place in /etc/cron.d /etc/fstab /etc/network /media /mnt /run/lock /usr/local/bin \
        /usr/local/lib /usr/local/share /var/lock /var/log /var/mail /var/run /var/spool/mail; do
        [ -e "$place" ] || echo "$place"; done)"
    same "/var/run is /run" "$(realpath /var/run)" "$(realpath /run)"
    same "/var/lock is /run/lock" "$(realpath /var/lock)" "$(realpath /run/lock)"
    none "no manual pages that nobody can read" "$(find /usr/share/man -type f ! -readable)"
    none "no programs that lead nowhere" "$(find /usr/bin /usr/sbin -xtype l)"
    none "no test programs beside the commands" "$(ls /usr/bin | grep -E '^hello_|_(oracle|smoke|stress|supervisor)$')"
    # execve(2) takes a name without a slash from the working directory, and this one has none.
    same "a bare name is no program" "$(cd /run/lock && start-stop-daemon -S -n no-such -a sh < /dev/null 2>&1 | grep -o 'No such file or directory')" \
        "No such file or directory"
}

# A new account, with the files that adduser gives it, and a umask that lets the group write.
home() {
    work=$(mktemp -d) && cp -R /etc/skel/. "$work" && cd "$work" || { bad=1; return; }
    umask 002
    echo 'set tabstop=3' > .vimrc
    HOME=$work TERM=dumb vi -c 'redir! > seen' -c 'set tabstop?' -c 'redir END' -c q < /dev/null > /dev/null 2>&1
    same "vi reads the .vimrc that its user made" "$(tr -d ' \n' < seen)" "tabstop=3"
    same "bash shows who, where, and the folder" "$(HOME=$work TERM=dumb bash -lic 'echo "${PS1@P}"' 2> /dev/null)" \
        "$(id -un)@$(uname -n):~\$ "
    same "sh finds what the machine's owner adds" "$(HOME=$work sh -lc 'echo "$PATH"' | tr : '\n' | grep -x /usr/local/bin)" /usr/local/bin
    mkdir bin
    same "sh finds the user's own programs" "$(HOME=$work sh -lc 'echo "${PATH%%:*}"')" "$work/bin"
    cd / && rm -rf "$work"
}

programs() {
    same "arguments can have a quarter of the stack" "$(ulimit -S -s 4096 && getconf ARG_MAX)" $((4096 * 256))
    # They take 1.4 MB with their pointers, and a quarter of 8 MiB is 2 MiB.
    same "a command takes the names of 100,000 files" "$(/usr/bin/printf '%s\n' $(seq 100000) | tail -n 1)" 100000
    # getauxval(3) of a debugger: AT_EUID is 12, and AT_NULL is last.
    same "/proc/self/auxv has the user" "$(od -An -v -tu8 -w16 /proc/self/auxv | awk '$1 == 12 { print $2 }')" "$(id -u)"
    same "/proc/self/auxv has an end" "$(od -An -v -tu8 -w16 /proc/self/auxv | tail -n 1 | tr -s ' ')" " 0 0"
}

# Not a case of the suite: rustc needs more than the 64 MiB that btest gives to a case.
rust() {
    work=$(mktemp -d) && cd "$work" || { bad=1; return; }
    echo 'fn main() { println!("{}", std::env::consts::ARCH); }' > arch.rs
    seen=$(rustc arch.rs 2>&1 && ./arch)
    want="rustc: there is no Rust toolchain in /opt/breenix/rust"
    [ ! -e /opt/breenix/rust/CURRENT ] || want=$(uname -m)
    same "rustc builds for this machine, or says that it cannot" "$seen" "$want"
    cd / && rm -rf "$work"
}

logs() {
    said=$(logrotate -d -s /dev/null /etc/logrotate.conf 2>&1)
    same "logrotate takes its settings" "$? $(echo "$said" | grep '^error')" "0 "
    # blogd ends syslog, auth.log, messages, and kernel.log at a size, and the files of logrotate the others.
    same "each log has one that ends it" "$(for log in auth.log btmp kernel.log messages syslog wtmp; do
        grep -rqE --exclude='*.factory' "^[^#]*/var/log/$log( |\$)" /etc/logrotate.d && echo "$log"; done)" "btmp
wtmp"
}

# The job of one minute. Its line and its file are known by their names, so that `ran` can be
# another process than `job`.
line="* * * * * id -un > /tmp/first-look.$(id -un) # first-look"

# table FILE: the crontab, empty where there is none. One that cannot be read is no table to
# write back, so it stays as it is.
table() {
    said=$(crontab -l 2>&1 > "$1") && return
    case $said in
        "no crontab for "*) : > "$1" ;;
        *) same "the crontab can be read" "$said" ""; return 1 ;;
    esac
}

# others OLD NEW: every line of the table OLD but the job's own. 1 says that there is no other.
others() { grep -vxF -e "$line" "$1" > "$2"; }

job() {
    rm -f "/tmp/first-look.$(id -un)"
    work=$(mktemp -d) && table "$work/old" || { bad=1; rm -rf "$work"; return; }
    others "$work/old" "$work/new"
    [ $? -le 1 ] && echo "$line" >> "$work/new" && crontab - < "$work/new"
    rm -rf "$work"
    same "crontab has the job" "$(crontab -l | tail -n 1)" "$line"
}

ran() {
    seconds=0
    while [ ! -s "/tmp/first-look.$(id -un)" ] && [ $seconds -lt 56 ]; do
        sleep 1
        seconds=$((seconds + 1))
    done
    same "cron ran it as its owner" "$(cat "/tmp/first-look.$(id -un)")" "$(id -un)"
    rm -f "/tmp/first-look.$(id -un)"
    work=$(mktemp -d) && table "$work/old" || { bad=1; rm -rf "$work"; return; }
    if grep -qxF -e "$line" "$work/old"; then
        others "$work/old" "$work/new"
        case $? in
            0) crontab - < "$work/new" ;;
            1) crontab -r ;;
        esac
    fi
    rm -rf "$work"
}

[ $# -gt 0 ] || set -- job generated devices disks processes names places home programs rust logs ran
for check; do
    "$check"
done
exit $bad
