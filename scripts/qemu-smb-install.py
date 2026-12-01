#!/usr/bin/env python3
"""Install the isolated QEMU SMB fixture on the boot host in the VM site."""
import argparse
import json
import re
import shlex
import subprocess

from vm_site import (QEMU_SMB_CONNECT, QEMU_SMB_INSTANCE, QEMU_SMB_LISTEN, QEMU_SMB_STATE,
                     load_site, qemu_smb_credentials, qemu_smb_host_guard, qemu_smb_ssh_host)


# This program runs as root inside the dedicated container only. Its stdin
# carries the existing VM site credentials and is never inherited by a command.
INSTALL = '''import fcntl, json, os, pwd, shutil, socket, subprocess, sys
from pathlib import Path

def run(*command, **kwargs):
    try:
        subprocess.run(command, check=True, stdin=subprocess.DEVNULL,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, **kwargs)
    except subprocess.CalledProcessError:
        raise SystemExit('setup command failed: ' + command[0])

user, password = json.load(sys.stdin)
state = Path(STATE)
state.mkdir(mode=0o700, exist_ok=True)
with (state / 'lease.lock').open('a') as lock:
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    ready = state / 'ready'
    ready.unlink(missing_ok=True)
    if not shutil.which('smbd'):
        env = dict(os.environ, DEBIAN_FRONTEND='noninteractive')
        run('apt-get', 'update', '-qq', env=env)
        run('apt-get', 'install', '-y', '-qq', '--no-install-recommends', 'samba', env=env)

    try:
        account = pwd.getpwnam(user)
    except KeyError:
        run('useradd', '--system', '--no-create-home', '--shell', '/usr/sbin/nologin', user)
        account = pwd.getpwnam(user)
    if account.pw_uid == 0:
        raise SystemExit('SMB fixture requires a non-root account')

    root = Path('/srv/smb')
    root.mkdir(exist_ok=True)
    config = [
        '[global]',
        '  interfaces = 127.0.0.1',
        '  bind interfaces only = yes',
        '  smb ports = 445',
        '  server min protocol = SMB3_00',
        '  map to guest = Never',
    ]
    for share in ('rw', 'rw302', 'enc', 'ro'):
        path = root / share
        path.mkdir(exist_ok=True)
        if share != 'ro':
            os.chown(path, account.pw_uid, account.pw_gid)
        config.extend(('', f'[{share}]', f'  path = {path}', f'  valid users = {user}',
                       '  read only = ' + ('yes' if share == 'ro' else 'no')))
        if share == 'enc':
            config.append('  server smb encrypt = required')

    readme = root / 'ro/README.txt'
    if not readme.exists():
        readme.write_text('Breenix SMB read-only fixture.\\n')
    # The 16x16 blue-and-white RGBA checkerboard pinned by gui-apps.
    drawing = bytes.fromhex(
        '89504e470d0a1a0a0000000d49484452000000100000001008060000001ff3ff61'
        '000000244944415478da6390cbbff91f19a30342f20cc3c0005235a0cb0f070346'
        'd3c1683a00620025f630aec23f58fa0000000049454e44ae426082')
    png = root / 'ro/drawing.png'
    if not png.exists() or png.read_bytes() != drawing:
        png.write_bytes(drawing)

    # smbpasswd reads twice from stdin rather than receiving a password in argv.
    status = subprocess.run(('smbpasswd', '-s', '-a', user), input=(password + '\\n') * 2,
                            text=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if status.returncode:
        raise SystemExit('setup command failed: smbpasswd')
    conf = Path('/etc/samba/smb.conf')
    updated = '\\n'.join(config) + '\\n'
    changed = not conf.exists() or conf.read_text() != updated
    if changed:
        new_conf = conf.with_suffix('.conf.new')
        new_conf.write_text(updated)
        run('testparm', '-s', str(new_conf))
        new_conf.replace(conf)
    run('systemctl', 'disable', '--now', 'nmbd')
    run('systemctl', 'enable', 'smbd')
    run('systemctl', 'restart' if changed else 'start', 'smbd')
    run('systemctl', 'is-active', '--quiet', 'smbd')
    with socket.create_connection(('127.0.0.1', 445), timeout=5):
        pass
    ready.touch()
'''


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.parse_args()
    try:
        site = load_site()
        host = qemu_smb_ssh_host(site)
        user, password = qemu_smb_credentials(site)
        if not re.fullmatch(r'[a-z_][a-z0-9_-]{0,31}', user):
            raise ValueError('SMB fixture needs a valid service account name')
        client = 'sudo -n incus'
        instance = QEMU_SMB_INSTANCE
        command = qemu_smb_host_guard() + f'''
if ! {client} info {instance} </dev/null >/dev/null 2>&1; then
    {client} init images:ubuntu/24.04 {instance} -c user.breenix.qemu-smb=1 -c boot.autostart=true </dev/null
fi
[ "$({client} config get {instance} user.breenix.qemu-smb)" = 1 ]
if ! {client} config device get {instance} smb listen </dev/null >/dev/null 2>&1; then
    {client} config device add {instance} smb proxy listen={QEMU_SMB_LISTEN} connect={QEMU_SMB_CONNECT} </dev/null
fi
[ "$({client} config device get {instance} smb listen)" = {QEMU_SMB_LISTEN} ]
[ "$({client} config device get {instance} smb connect)" = {QEMU_SMB_CONNECT} ]
case "$({client} list {instance} -c s --format csv)" in
    STOPPED) {client} start {instance} </dev/null ;;
    RUNNING) ;;
    *) exit 1 ;;
esac
exec {client} exec {instance} -- python3 -u -c '''
        command += shlex.quote('STATE = ' + repr(QEMU_SMB_STATE) + '\n' + INSTALL)
        # Forward only diagnostics that name fixed setup commands.
        result = subprocess.run(['ssh', '-S', 'none', '-o', 'BatchMode=yes',
                                 '-o', 'ConnectTimeout=10', host, command],
                                input=json.dumps([user, password]), text=True, capture_output=True)
        if result.returncode:
            detail = re.search(r'^setup command failed: (apt-get|useradd|smbpasswd|testparm|systemctl)$',
                               result.stderr, re.MULTILINE)
            failed = f' after {detail[1]}' if detail else ''
            raise RuntimeError(f'fixture installation failed{failed} (SSH exit {result.returncode})')
    except (OSError, ValueError, RuntimeError) as error:
        parser.exit(1, f'qemu-smb-install: {error}\n')
    print('QEMU SMB fixture ready')


if __name__ == '__main__':
    main()
