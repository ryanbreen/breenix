#!/usr/bin/env python3
"""Stage init's GUI suite selection and site time servers on a writable QEMU root."""
import argparse
from pathlib import Path
import re
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent / 'metal'))
from metal_root import init_desktop_selection, require_e2fsprogs, smb_gui_selection
from vm_site import load_site, qemu_smb_credentials


def stage(image, suite, case, forward_port):
    gui = smb_gui_selection('suite', suite, case or None)
    desktop = init_desktop_selection('suite', suite, case or None)
    network = 'network-shares' in suite.split(',')
    smb = gui or network
    if not desktop and not smb:
        return
    site = load_site()
    if smb:
        user, password = qemu_smb_credentials(site)
        if not forward_port or not forward_port.isdecimal() or not 1 <= int(forward_port) <= 65535:
            raise ValueError('SMB forwarding port required')
        host, port = '10.0.2.2', forward_port
    servers = site['SNTP_SERVERS'].split()
    if len(servers) > 8 or any(not re.fullmatch(r'[A-Za-z0-9](?:[A-Za-z0-9.-]{0,251}[A-Za-z0-9])?', name) for name in servers):
        raise ValueError('SNTP_SERVERS needs up to eight DNS names or IPv4 addresses')
    debugfs, = require_e2fsprogs('debugfs')
    image = Path(image).resolve()
    with tempfile.TemporaryDirectory(prefix='qemu-desktop-') as tmp:
        tmp = Path(tmp)
        files = {'/etc/breenix/sntp-servers': (''.join(name + '\n' for name in servers), '0644')}
        if smb:
            files['/etc/breenix/smb-test.cred'] = (f'username={user}\npassword={password}\n', '0600')
            files['/etc/breenix/smb-test-server'] = (f'{host} {port}\n', '0600')
        if desktop:
            files['/etc/breenix/desktop-suite'] = ('gui-apps\n', '0644')
        if gui:
            files['/etc/shares'] = (''.join(
                f'//{host}/{share} /mnt/guskit-{share} smb credfile=/etc/breenix/smb-test.cred,port={port}\n'
                for share in ('rw', 'ro')), '0644')
        commands = ['mkdir /mnt'] if smb else []
        for path in ('/mnt/guskit-rw', '/mnt/guskit-ro') if smb else ():
            commands.extend([f'mkdir {path}', f'set_inode_field {path} mode 040755',
                             f'set_inode_field {path} uid 0', f'set_inode_field {path} gid 0'])
        for path, (content, mode) in files.items():
            source = tmp / Path(path).name
            source.touch(mode=0o600)
            source.write_text(content)
            commands.extend([f'rm {path}', f'write {source} {path}',
                             f'set_inode_field {path} mode 010{mode}',
                             f'set_inode_field {path} uid 0', f'set_inode_field {path} gid 0'])
        command_file = tmp / 'commands'
        command_file.write_text('\n'.join(commands) + '\n')
        subprocess.run([debugfs, '-w', '-f', str(command_file), str(image)], check=True, capture_output=True)
        for path, (content, _) in files.items():
            result = subprocess.run([debugfs, '-R', 'cat ' + path, str(image)], check=True, capture_output=True)
            if result.stdout != content.encode():
                raise ValueError('desktop staging readback differs: ' + path)



if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('image', type=Path)
    parser.add_argument('suite')
    parser.add_argument('case')
    parser.add_argument('--forward-port', default='')
    args = parser.parse_args()
    stage(args.image, args.suite, args.case, args.forward_port)
