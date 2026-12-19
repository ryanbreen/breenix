"""Build nuageinit input for a fresh FreeBSD replay VM."""
import argparse
import base64
from pathlib import Path
import re
import subprocess


def public_key(path):
    fields = path.read_text().split()
    if len(fields) < 2 or fields[0] != "ssh-ed25519":
        raise ValueError("expected an Ed25519 public key")
    key = base64.b64decode(fields[1], validate=True)
    if len(key) != 51 or not key.startswith(b"\0\0\0\x0bssh-ed25519\0\0\0 "):
        raise ValueError("invalid Ed25519 public key")
    return " ".join(fields[:2])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("account")
    parser.add_argument("login", type=Path)
    parser.add_argument("signer", type=Path)
    args = parser.parse_args()
    if not re.fullmatch("[a-z][a-z0-9_]{0,15}", args.account):
        parser.error("invalid account")
    login = public_key(args.login)
    signer = public_key(args.signer)
    if login == signer:
        parser.error("use a separate bundle signing key")
    jail = Path(__file__).with_name("freebsd-chroot-jail.sh")
    payload = base64.b64encode(jail.read_bytes()).decode("ascii")
    args.directory.mkdir(mode=0o700)
    (args.directory / "meta-data").write_text("instance-id: breplay\n")
    script = args.directory / "user-data"
    script.write_text(f"""#!/bin/sh
set -eu
# Publish one provisioning record on the secondary (serial) console.
umask 077
log=$(mktemp /var/run/breplay-seed.XXXXXXXX)
exec >"$log" 2>&1
trap 'echo "Seed status $?"; cat "$log" > /dev/ttyu0' EXIT
if ! grep -q '^root:[*]LOCKED[*]' /etc/master.passwd; then
    pw lock root
fi
grep -q '^root:[*]LOCKED[*]' /etc/master.passwd
echo 'Root console password locked'
if pw usershow freebsd >/dev/null 2>&1; then pw lock freebsd; fi
ssh-keygen -A
cat /etc/ssh/ssh_host_ed25519_key.pub
printf '%s\\n' 'UsePAM yes' 'AuthenticationMethods publickey' 'PubkeyAuthentication yes' \\
    'PasswordAuthentication no' 'KbdInteractiveAuthentication no' \\
    'PermitRootLogin no' 'AllowUsers {args.account}' > /etc/ssh/sshd_config
echo 'Checking SSH policy'
/usr/sbin/sshd -T > "$log.ssh"
grep -iE '^(authenticationmethods|passwordauthentication|kbdinteractiveauthentication|permitrootlogin|allowusers) ' "$log.ssh"
service sshd enable
if service sshd onestatus; then service sshd reload; else service sshd start; fi
echo 'Installing login key'
home=/home/{args.account}
pw useradd {args.account} -d "$home" -m -s /bin/sh -w no
install -d -m 0700 -o {args.account} "$home/.ssh"
printf '%s\\n' 'restrict {login}' > "$home/.ssh/authorized_keys"
chown {args.account} "$home/.ssh/authorized_keys"

umask 022
echo 'Installing doas'
env ASSUME_ALWAYS_YES=yes pkg install -y doas
jail=/usr/local/sbin/freebsd-chroot-jail
printf '%s\\n' '{payload}' | base64 -d > "$jail"
chmod 0555 "$jail"
sha256 "$jail"
printf '%s\\n' 'breplay {signer}' > /usr/local/etc/breplay.signers
printf '%s\\n' "permit nopass {args.account} as root cmd $jail args" > /usr/local/etc/doas.conf
chmod 0644 /usr/local/etc/doas.conf
echo 'Replay provisioning complete'
""")
    subprocess.run(["sh", "-n", script], check=True)


if __name__ == "__main__":
    main()
