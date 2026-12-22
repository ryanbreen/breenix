"""The family SMB share on the dev VM (docs/dev-vm.md, "The family share").

The VM site's SHARE_FILE names a private file on the Mac, owned by the user and
mode 0600, with these lines:

  SOURCE=//HOST/SHARE
  USERNAME=account
  PASSWORD=secret
  PORT=445          (optional)
  DOMAIN=WORKGROUP  (optional)

`build` and `upgrade` stage the share's mount into each new system disk, so an
upgrade keeps it; `provision` links it into the operator's home as `Shared`.
Without SHARE_FILE nothing is staged or linked.
"""
from pathlib import Path
import re
import tempfile

import vm_site

MOUNT = '/mnt/shared'
CREDENTIALS = '/etc/breenix/shared.cred'
TABLE = '/etc/shares'
LINK = 'Shared'
FIELDS = {'SOURCE', 'USERNAME', 'PASSWORD', 'PORT', 'DOMAIN'}
# /etc/shares splits on whitespace and its options on commas, so neither may appear.
SOURCE = re.compile(r'//[A-Za-z0-9](?:[A-Za-z0-9.-]{0,251}[A-Za-z0-9])?/[A-Za-z0-9_.$-]{1,80}')


def load(site):
    """The guest files for the configured share: path -> (content, mode). None without a share."""
    name = site.get('SHARE_FILE', '')
    if not name:
        return None
    values = vm_site.read_private(Path(name).expanduser(), 'share')
    unknown = sorted(set(values) - FIELDS)
    if unknown:
        raise ValueError('share file has unknown fields: ' + ', '.join(unknown))
    source = values.get('SOURCE', '')
    if not SOURCE.fullmatch(source):
        raise ValueError('share file needs SOURCE=//HOST/SHARE (letters, digits, . _ $ -)')
    port = values.get('PORT', '445')
    if not port.isdecimal() or not 1 <= int(port) <= 65535:
        raise ValueError('share file PORT must be 1-65535')
    if not values.get('USERNAME') or not values.get('PASSWORD'):
        raise ValueError('share file needs USERNAME and PASSWORD')
    if any(c in value for value in values.values() for c in '\r\n\x00'):
        raise ValueError('share file values must be single lines')
    uid = site['OPERATOR_UID']
    if not uid.isdecimal():
        raise ValueError('VM site OPERATOR_UID must be a number')
    credentials = f'username={values["USERNAME"]}\npassword={values["PASSWORD"]}\n'
    if values.get('DOMAIN'):
        credentials += f'domain={values["DOMAIN"]}\n'
    # The operator's group has the operator's uid (scripts/vm-image.py).
    options = f'credfile={CREDENTIALS},port={int(port)},uid={uid},gid={uid}'
    return {TABLE: (f'{source} {MOUNT} smb {options}\n', 0o644), CREDENTIALS: (credentials, 0o600)}


def stage(image, files, debugfs):
    """Write the share's files and its mount directory into an ext2 system image, as root's."""
    if files is None:
        return
    for path in ('/mnt', MOUNT):
        debugfs(image, f'mkdir {path}', True)
        set_root(image, path, 0o40755, debugfs)
    with tempfile.TemporaryDirectory(prefix='devvm-share-', dir=Path(image).parent) as scratch:
        for index, (path, (content, mode)) in enumerate(files.items()):
            source = Path(scratch) / str(index)
            source.touch(mode=0o600)
            source.write_text(content)
            debugfs(image, f'rm {path}', True)
            debugfs(image, f'write {source} {path}', True)
            set_root(image, path, 0o100000 | mode, debugfs)
            # debugfs reports success even when a command fails.
            if debugfs(image, f'cat {path}') != content:
                raise ValueError(f'share staging readback differs for {path}')


def set_root(image, path, mode, debugfs):
    for field, value in (('mode', f'0{mode:o}'), ('uid', 0), ('gid', 0)):
        debugfs(image, f'set_inode_field {path} {field} {value}', True)
    stat = debugfs(image, f'stat {path}')
    if f'Mode:  {mode & 0o7777:04o}' not in stat or not re.search(r'User:\s+0\s+Group:\s+0\b', stat):
        raise ValueError(f'share staging failed for {path}')


def provision(guest, site):
    """Link the share into the operator's home, once, and say whether it is mounted."""
    if load(site) is None:
        return
    # sshd runs a command's words without a shell, so each check is its own command.
    if guest(f'/bin/test -L {LINK}').returncode == 0:
        pass
    elif guest(f'/bin/test -e {LINK}').returncode == 0:
        print(f'~/{LINK} exists and is not a link, so it was left alone')
    else:
        guest(f'/bin/ln -s {MOUNT} {LINK}', check=True)
    mounts = guest('/bin/cat /proc/mounts', check=True, capture_output=True, text=True).stdout
    if any(line.split()[1:2] == [MOUNT] for line in mounts.splitlines()):
        print(f'the family share is mounted at {MOUNT}, linked as ~/{LINK}')
    else:
        print(f'the family share is not mounted at {MOUNT}: the guest could not reach it at boot; '
              'start the VM again once the share is reachable')
