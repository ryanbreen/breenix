# What bash does before ~/.bashrc in a shell with a prompt.
case $- in
    *i*) ;;
    *) return 0 ;;
esac

shopt -s checkwinsize
PS1='\u@\h:\w\$ '

# A command that is not here, but that a user of another system looks for.
command_not_found_handle() {
    local hint
    case $1 in
        apt | apt-get | dpkg | dnf | yum | apk | pacman) hint='Breenix has no packages to install. "man breenix" tells what it has.' ;;
        systemctl | service) hint='svc shows the services, and "sudo svc restart NAME" restarts one.' ;;
        journalctl) hint='the logs are files in /var/log.' ;;
        vim | nvim) hint='the editor is vi.' ;;
        nginx) hint='teapot is the web server, and reads /etc/nginx/nginx.conf.' ;;
        certbot) hint='waxseal gets certificates.' ;;
        timedatectl) hint='date shows and sets the time, and /etc/localtime leads to the zone.' ;;
        hostnamectl) hint='hostname shows the name, and /etc/hostname keeps it.' ;;
    esac
    printf '%s: %s: command not found\n' "${0##*/}" "$1" >&2
    if [ -n "$hint" ]; then printf 'On Breenix, %s\n' "$hint" >&2; fi
    return 127
}
