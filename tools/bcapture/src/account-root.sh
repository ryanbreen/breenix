# /etc is a private tmpfs. Supply only the fixture and Unix PAM policy.
set -eu
cp -a db/etc/. /etc/
mkdir -p /etc/pam.d
printf 'password required pam_unix.so sha512\n' >/etc/pam.d/newusers
printf 'auth required pam_rootok.so\naccount required pam_unix.so\n' >/etc/pam.d/groupmems
status=0
"$@" || status=$?
cp -p /etc/passwd /etc/group /etc/shadow /etc/gshadow db/etc/
exit "$status"
