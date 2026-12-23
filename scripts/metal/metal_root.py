"""Write boot-specific files onto a staged ext2 RAM disk and verify their bytes.

An install boot (docs/metal/README.md, "The disks") also gets the storage record `install-root <boot>` in the
image's first sector, which ext2 leaves unused: it asks the kernel to copy the RAM disk onto the machine's disk.
"""
import base64
import json
from pathlib import Path
import re
import hashlib
import struct
import hmac
import time
import os
import shutil
import subprocess
import tempfile
import secrets
import sys
from urllib.parse import urlsplit, urlunsplit
from metal_probe import PROBE_PATH, PROBE_SHA256
import transfer_fixture


SMB_CONFIG_PATH = Path('/etc/breenix-metal/smb-test.json')


def smb_gui_selection(mode, suite, case=None):
    """Gus Kit uses init's boot-mounted shares, including when selected by case."""
    return (mode == 'suite' and 'gui-apps' in (suite or '').split(',')
            and (case is None or case.split('/')[0] == 'guskit'))


def init_desktop_selection(mode, suite, case=None):
    """init runs the GUI suite under its service supervisor, as for the whole suite, when the
    selection reaches a category that needs those services: Gus Kit's boot-mounted shares, or
    Preferences' time service (its network time cases stop and restart it)."""
    return (mode == 'suite' and 'gui-apps' in (suite or '').split(',')
            and (case is None or case.split('/')[0] in ('guskit', 'preferences')))


def require_e2fsprogs(*commands):
    """Resolve PATH, Linux sbin and Homebrew's keg before doing any staging."""
    found = []
    for command in commands:
        candidates = (command, '/usr/sbin/' + command, '/sbin/' + command,
                      '/opt/homebrew/opt/e2fsprogs/sbin/' + command,
                      '/usr/local/opt/e2fsprogs/sbin/' + command)
        executable = next((path for candidate in candidates if (path := shutil.which(candidate))), None)
        if executable is None:
            install = 'brew install e2fsprogs' if sys.platform == 'darwin' else 'sudo apt-get install e2fsprogs'
            raise ValueError(f'missing prerequisite: {command} (e2fsprogs); install with: {install}')
        found.append(executable)
    return found


RECORD_MAGIC = b'BREENIX-STORAGE 1\n'
SECTOR = 512
# A suite boot's host-key path (docs/console/contract.md section 10): the boot loop types HID boot reports on the
# serial console and the shared host input devices (scripts/hostkeys.py, ReplayKeys).
HOSTKEYS = 'host-channel'


def install_record(boot_id, partition=None):
    """The first sector asking the kernel to install this RAM disk on the hardware disk: on the persistent layout,
    into the test root partition with unique GUID `partition` (kernel/src/block/install.rs)."""
    if not re.fullmatch(r'[A-Za-z0-9-]{1,64}', boot_id or ''):
        raise ValueError('an install needs a boot id')
    if partition is not None and not re.fullmatch(r'[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}', partition):
        raise ValueError('an install partition must be a GUID')
    line = RECORD_MAGIC + (f'install-root {boot_id} {partition}\n' if partition else f'install-root {boot_id}\n').encode()
    return line + bytes(SECTOR - len(line))


def root_record(boot_id, size, digest):
    """The first sector the kernel writes last when that install succeeds."""
    line = RECORD_MAGIC + f'root {boot_id} {size} {digest}\n'.encode()
    return line + bytes(SECTOR - len(line))


# The BreenFS incompat masks the boot manager's reader supports
# (scripts/metal/efi-stub/src/breenfs_files.rs): BASE, and BASE|JOURNAL,
# whose committed journal records it applies before reading files
# (docs/plans/breenfs-v2/design.md 2), each with or without INODE_FLAGS
# and POSIX_ACL, whose inode bytes it accepts (docs/fs/breenfs-format.md).
BREENFS_INCOMPAT_READABLE = (1, 3, 5, 7, 9, 11, 13, 15)


def breenfs_incompat(source):
    """The incompat mask a kernel's kernel/src/fs/breenfs/format.rs writes and accepts, or None if the source
    declares no mask this parser recognizes. v1 writes exactly BASE; v2 names INCOMPAT_KNOWN and refuses a slot
    without BASE or with a bit beyond it."""
    known = re.search(r'(?m)^pub const INCOMPAT_KNOWN: u64 = ([A-Z_ |]+);$', source)
    bits = dict(re.findall(r'(?m)^pub const (INCOMPAT_[A-Z_]+): u64 = (\d+);$', source))
    names = known.group(1).split(' | ') if known else []
    if (names and all(name in bits for name in names)
            and 's.incompat & INCOMPAT_BASE == 0' in source and 's.incompat & !INCOMPAT_KNOWN != 0' in source):
        mask = 0
        for name in names:
            mask |= int(bits[name])
        return mask
    if re.findall(r'(?m)^\s*incompat: (\d+),$', source) == ['1'] and 's.incompat == 1' in source:
        return 1
    return None


def newest_breenfs_ring_a(handle, size):
    """Identify the newest structurally valid ring A superblock."""
    valid = []
    for slot in range(4):
        handle.seek((16 + slot) * 4096)
        data = handle.read(4096)
        if len(data) != 4096 or data[:8] != b'BREENFSS':
            continue
        crc = 0xffffffff
        for byte in data[12:]:
            crc ^= byte
            for _ in range(8):
                crc = (crc >> 1) ^ (0x82f63b78 if crc & 1 else 0)
        generation = struct.unpack_from('<Q', data, 32)[0]
        if ((crc ^ 0xffffffff) != struct.unpack_from('<I', data, 8)[0]
                or struct.unpack_from('<I', data, 12)[0] != 1
                or not generation or generation % 4 != slot or data[40:42] != bytes((0, slot))
                or struct.unpack_from('<II', data, 44) != (4096, 16384)
                or not 24 <= struct.unpack_from('<Q', data, 56)[0] <= size // 4096
                or struct.unpack_from('<Q', data, 80)[0] not in BREENFS_INCOMPAT_READABLE):
            continue
        valid.append(generation)
    return max(valid, default=None)


def write_install_record(image, boot_id, partition=None):
    """Put the install request in sector 0 and return what the kernel will write to the disk."""
    record = install_record(boot_id, partition)
    with open(image, 'r+b') as handle:
        first = handle.read(SECTOR)
        handle.seek(1024 + 56)
        magic = handle.read(2)
        breenfs = newest_breenfs_ring_a(handle, os.fstat(handle.fileno()).st_size)
        if len(first) != SECTOR or any(first) or (magic != b'\x53\xef' and breenfs is None):
            raise ValueError('the root image has no unused first sector before its filesystem superblock')
        handle.seek(0)
        handle.write(record)
    with open(image, 'rb') as handle:
        if handle.read(SECTOR) != record:
            raise ValueError('the install record readback differs')
        digest = hashlib.sha256()
        while chunk := handle.read(1 << 20):
            digest.update(chunk)
    size = Path(image).stat().st_size
    if size % SECTOR or size <= SECTOR:
        raise ValueError('the root image is not a whole number of sectors')
    digest = digest.hexdigest()
    return {'installedBy': boot_id, 'lba': 0, 'bytes': size, 'sha256AfterRecord': digest,
            **({'partition': partition} if partition else {}),
            'rootRecordSha256': hashlib.sha256(root_record(boot_id, size, digest)).hexdigest()}


def convert_breenfs(image, tools_dir, debugfs):
    """Convert the verified ext2 tree without requiring cargo or a container."""
    helper = tools_dir / 'ext2-owners.py'
    if not helper.is_file():
        helper = Path(__file__).resolve().parents[1] / 'ext2-owners.py'
    with tempfile.TemporaryDirectory(prefix='metal-breenfs-') as temporary:
        work = Path(temporary)
        tree = work / 'tree'
        tree.mkdir()
        result = subprocess.run([debugfs, '-R', f'rdump / {tree}', str(image)],
                                check=True, capture_output=True)
        for line in result.stderr.decode(errors='replace').splitlines():
            if not re.match(r'^(debugfs [0-9]|(?:rdump|dump_file): Operation not permitted while changing ownership of )', line):
                raise ValueError('debugfs rdump failed: ' + line)
        # Carry the seed's count through --populate with the rest of the tree.
        # It describes the source fixture's geometry, which conversion changes.
        fixture = tree / 'usr/libexec/breenix/test/dir-blocks'
        receipt = fixture.with_name('dir-blocks-count')
        if fixture.is_dir() and (not receipt.is_file() or not re.fullmatch(rb'[1-9][0-9]*\n', receipt.read_bytes())):
            raise ValueError('the ext2 cookie fixture lacks a valid dir-blocks-count receipt')
        env = dict(os.environ, PATH=str(Path(debugfs).parent) + os.pathsep + os.environ.get('PATH', ''))
        owners = work / 'owners'
        with owners.open('wb') as output:
            subprocess.run([sys.executable, str(helper), '--list', str(image)], check=True, stdout=output, env=env)
        subprocess.run([sys.executable, str(helper), '--restore-links', str(image), str(tree)], check=True, env=env)
        converted = work / 'root.img'
        result = subprocess.run([str(tools_dir / 'breenfs-mkfs'), '--populate', str(tree), '--owners', str(owners),
                                 '--extents', '--size', str(image.stat().st_size), str(converted)],
                                check=True, capture_output=True)
        extents = result.stdout.splitlines()
        if not extents or any(not re.fullmatch(rb'[0-9]+ [0-9]+', line) for line in extents):
            raise ValueError('invalid breenfs extent list')
        subprocess.run([str(tools_dir / 'breenfs-check'), '--full', str(converted)], check=True, capture_output=True)
        digest = hashlib.sha256()
        with converted.open('rb') as source:
            while chunk := source.read(1 << 20):
                digest.update(chunk)
        shutil.copyfile(converted, image)
        return {'extentCount': len(extents), 'breenfsSha256': digest.hexdigest()}


def console_identity(site):
    user, password = site.get('CONSOLE_USER'), site.get('CONSOLE_PASSWORD', '')
    if user != 'root' or not 20 <= len(password) <= 256 or not re.fullmatch(r'[A-Za-z0-9_-]+', password):
        raise ValueError('console staging needs a root account and a private strong password')
    key = site.get('CONSOLE_IDENTITY_KEY', '')
    if not re.fullmatch(r'[0-9a-f]{64}', key):
        raise ValueError('console staging needs a private random identity key')
    return hmac.new(bytes.fromhex(key), (user + '\0' + password).encode(), hashlib.sha256).hexdigest()


# The site fields naming the operator's account, uid, password hash and SSH public key, staged by install-persistent
# only (docs/metal/README.md, "SSH and the machine state store"): a public key line (a private key is refused) and a
# SHA-512-crypt hash (a password is refused).
OPERATOR_USER_FIELD = 'OPERATOR_USER'
OPERATOR_UID_FIELD = 'OPERATOR_UID'
OPERATOR_HASH_FIELD = 'OPERATOR_PASSWORD_HASH'
OPERATOR_KEY_FIELD = 'OPERATOR_SSH_PUBLIC_KEY'
OPERATOR_ACCOUNT = '/etc/breenix/operator-account'
# The account name and key on a users suite boot's test root, for the ssh category's cases that the boot host's
# OpenSSH answers (scripts/metal/users-hostssh). persistent-install leaves /etc/breenix/test-ssh behind.
OPERATOR_FIXTURE = '/etc/breenix/test-ssh/operator-account'
# An ordinary account's uid (docs/users/design.md, section 3: system IDs are 0-999).
OPERATOR_UIDS = range(1000, 60001)
# SHA-512-crypt: `$6$`, an optional `rounds=N$`, a salt of up to 16 characters, then 86 characters of hash.
SHA512_CRYPT = re.compile(r'\$6\$(?:rounds=[0-9]+\$)?[./0-9A-Za-z]{1,16}\$[./0-9A-Za-z]{86}')


def operator_account(site):
    """The installer's operator file: `user <name>`, `uid <number>`, `password <hash>` and `key <line>`, from the
    site's account name, uid, SHA-512-crypt password hash and checked public key lines."""
    fixture = operator_fixture(site)
    uid = site.get(OPERATOR_UID_FIELD, '').strip()
    if not re.fullmatch(r'[1-9][0-9]*', uid) or int(uid) not in OPERATOR_UIDS:
        raise ValueError(f'install-persistent needs {OPERATOR_UID_FIELD}: a uid from 1000 to 60000')
    hashed = site.get(OPERATOR_HASH_FIELD, '').strip()
    if not SHA512_CRYPT.fullmatch(hashed):
        raise ValueError(f'install-persistent needs {OPERATOR_HASH_FIELD}: a SHA-512-crypt hash, not a password')
    user = fixture.splitlines()[0]
    return f'{user}\nuid {uid}\npassword {hashed}\n' + ''.join(f'key {key}\n' for key in operator_keys(site))


def operator_keys(site):
    """The current key field, then optional numbered fields in numeric order (one key per site line)."""
    fields = []
    for field in site:
        if field.startswith(OPERATOR_KEY_FIELD + '_'):
            suffix = field[len(OPERATOR_KEY_FIELD) + 1:]
            if not re.fullmatch(r'[1-9][0-9]*', suffix):
                raise ValueError('operator public key fields need positive decimal suffixes')
            fields.append((int(suffix), field))
    return [checked_operator_key(site, field) for field in
            [OPERATOR_KEY_FIELD] + [field for _, field in sorted(fields)]]


def checked_operator_key(site, field):
    line = site.get(field, '').strip()
    match = re.fullmatch(r'(ssh-ed25519|ssh-rsa) ([A-Za-z0-9+/]+={0,2})(?: ([\x21-\x7e][\x20-\x7e]*))?', line)
    if not match:
        raise ValueError(f'install-persistent needs {field}: one ssh-ed25519 or ssh-rsa public key line')
    try:
        blob = base64.b64decode(match.group(2), validate=True)
    except ValueError:
        raise ValueError(f'{field} is not valid base64') from None
    kind = match.group(1).encode()
    if blob[:4] != struct.pack('>I', len(kind)) or blob[4:4 + len(kind)] != kind:
        raise ValueError(f'{field} names {match.group(1)} but holds another key type')
    return line


def operator_fixture(site):
    """`user <name>` and `key <line>`: the operator's account name and one checked ssh-ed25519 or ssh-rsa public key
    line, for a users suite boot's ssh cases."""
    user = site.get(OPERATOR_USER_FIELD, '').strip()
    if not re.fullmatch(r'[a-z_][a-z0-9_-]{0,31}', user) or user == 'root':
        raise ValueError(f'install-persistent needs {OPERATOR_USER_FIELD}: a lowercase account name other than root')
    line = checked_operator_key(site, OPERATOR_KEY_FIELD)
    return f'user {user}\nkey {line}\n'


# The users suite's wheel fixture account (scripts/install-layout.sh), which a console boot logs in as once the image
# carries it, so the challenge exercises an ordinary account's console login; the account reaches root through sudo or su.
# Root keeps its own console login (ruling S14) with the same staged password.
CONSOLE_FIXTURE = 'uw'
CONSOLE_FIXTURE_HOME = '/etc/breenix/test-users/uw'


def console_account(passwd):
    """The account a console boot of an image with this passwd text logs in as: the wheel fixture when the image
    carries it, root for images from before the users effort's login milestone."""
    fields = [line.split(':') for line in passwd.splitlines()]
    present = any(len(f) == 7 and f[0] == CONSOLE_FIXTURE and f[5] == CONSOLE_FIXTURE_HOME for f in fields)
    return CONSOLE_FIXTURE if present else 'root'


def console_hash(site, hasher):
    alphabet = './0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz'
    salt = ''.join(secrets.choice(alphabet) for _ in range(16))
    try:
        result = subprocess.run([str(hasher)], input=site['CONSOLE_PASSWORD'].encode() + b'\0$6$' + salt.encode(),
                                capture_output=True, check=True, timeout=30)
    except (OSError, subprocess.SubprocessError):
        raise ValueError('console password hashing failed') from None
    value = result.stdout.decode('ascii', errors='replace')
    if not re.fullmatch(r'\$6\$' + re.escape(salt) + r'\$[./A-Za-z0-9]{86}', value):
        raise ValueError('console password hash is malformed')
    return value


def console_shadow(site, hasher, image_shadow='', account='root'):
    """The image's shadow with the console password set for root (su's target) and for `account`, each with its
    own salt; the image's other lines are kept as they are."""
    console_identity(site)
    day = str(int(time.time() // 86400))
    staged = {name: name + ':' + console_hash(site, hasher) + ':' + day + ':0:99999:7:::' for name in ('root', account)}
    lines = [staged.pop(line.split(':')[0], line) for line in image_shadow.splitlines() if line]
    return '\n'.join(lines + list(staged.values())) + '\n'


def stage_root(image, mode, suite, site, writer=None, install=None, hasher=None, idle_minutes=None, replug=False, xhci_fault=None,
               install_partition=None, operator=None, watchdog_fault=None, power_token=None, gt710_upload=None, screen_proof=False, screen_known=None, smb_config=None, case=None, root_fs='ext2', tools_dir=None):
    """`operator`, the operator file (operator_account), is written for install-persistent's userland only."""
    if root_fs not in ('ext2', 'breenfs') or (root_fs == 'breenfs' and tools_dir is None):
        raise ValueError('breenfs staging needs a tools directory')
    if watchdog_fault not in (None, 'feeder-hang', 'health-hang') or (watchdog_fault and mode != 'default'):
        raise ValueError('invalid watchdog fault-test target')
    if xhci_fault is not None and (xhci_fault not in ('reset-device', 'short-read')
                                   or mode != 'console' or install or idle_minutes is not None or replug):
        raise ValueError('invalid xHCI fault-test target')
    if mode not in ('default', 'shell', 'probe', 'suite', 'console', 'tests', 'persistent-migrate', 'persistent-install'):
        raise ValueError('unsupported RAM-disk boot mode')
    # The testing kernel has production init compiled out and does not read the boot target: its root is a default boot's.
    staged = 'default' if mode == 'tests' else mode
    # A list runs each suite in turn (docs/suites/README.md, "Several suites in one boot").
    if mode == 'suite' and not re.fullmatch(r'[a-z0-9]+(?:-[a-z0-9]+)*(?:,[a-z0-9]+(?:-[a-z0-9]+)*)*', suite or ''):
        raise ValueError('suite mode needs a suite id')
    first = suite.split(',')[0] if suite else None
    if mode != 'suite' and suite:
        raise ValueError('a suite needs suite mode')
    if idle_minutes is not None and (mode != 'console' or not 1 <= idle_minutes <= 240):
        raise ValueError('console idle must be 1 through 240 minutes')
    if replug and (mode != 'console' or idle_minutes is not None):
        raise ValueError('replug needs a measured console boot, without session idle options')
    # Only explicitly guest-designated values cross from the host's site file.
    lines = []
    for key, value in sorted(site.items()):
        if not key.startswith('GUEST_'):
            continue
        if (not re.fullmatch(r'GUEST_[A-Z][A-Z0-9_]*', key)
                or re.search(r'PASS|SECRET|TOKEN|CREDENTIAL|KEY', key)
                or any(char in value for char in '\r\n\x00')):
            raise ValueError('invalid guest site field')
        lines.append(key.removeprefix('GUEST_') + '=' + value + '\n')
    if mode == 'probe':
        if not site.get('BOOT_URL'):
            raise ValueError('probe staging needs BOOT_URL')
        url = urlsplit(site['BOOT_URL'])
        lines += ['METAL_FETCH_URL=' + urlunsplit((url.scheme, url.netloc, PROBE_PATH, '', '')) + '\n',
                  'METAL_FETCH_SHA256=' + PROBE_SHA256 + '\n']
    debugfs, = require_e2fsprogs('debugfs')
    image = Path(image).resolve()
    # Default boots use the same getty login as explicit console boots.
    account = shadow = None
    if mode in ('default', 'console'):
        read = lambda path: subprocess.run([debugfs, '-R', f'cat {path}', str(image)], check=True,
                                           capture_output=True).stdout.decode('utf-8', errors='replace')
        account = console_account(read('/etc/passwd'))
        shadow = console_shadow(site, hasher, read('/etc/shadow'), account)
    packaged = Path(__file__).resolve().with_name('write-boot-target.sh')
    writer = Path(writer) if writer else (packaged if packaged.is_file() else
                                         Path(__file__).resolve().parents[1] / 'write-boot-target.sh')
    writer_hash = hashlib.sha256(writer.read_bytes()).hexdigest()
    target = first if mode == 'suite' else '--' + staged
    try:
        writer_args = ['bash', str(writer), str(image), target]
        if root_fs == 'breenfs':
            writer_args += ['', '', '', '', 'breenfs']
        subprocess.run(writer_args, check=True, capture_output=True,
                       env=dict(os.environ, BREENIX_REQUIRE_DEBUGFS='1',
                                BREENIX_CONSOLE_IDLE_MINUTES='' if idle_minutes is None else str(idle_minutes),
                                BREENIX_CONSOLE_REPLUG='1' if replug else '0',
                                BREENIX_HOSTKEYS=HOSTKEYS if mode == 'suite' else ''))
    except subprocess.CalledProcessError as error:
        raise ValueError('RAM-disk boot-target staging failed') from error
    with tempfile.TemporaryDirectory(prefix='metal-root-') as scratch:
        scratch = Path(scratch)
        sntp = site.get('SNTP_SERVERS', '').split()
        if len(sntp) > 8 or any(not re.fullmatch(r'[A-Za-z0-9](?:[A-Za-z0-9.-]{0,251}[A-Za-z0-9])?', name) for name in sntp):
            raise ValueError('SNTP_SERVERS needs up to eight DNS names or IPv4 addresses')
        files = {'site.env': ''.join(lines), 'sntp-servers': ''.join(name + '\n' for name in sntp)}
        files['gt710-upload']=(gt710_upload+'\n') if gt710_upload else ''
        # Replace this file so ordinary staging disarms a prior fault.
        files['watchdog-fault'] = '' if watchdog_fault is None else watchdog_fault + '\n'
        files['xhci-fault'] = '' if xhci_fault is None else xhci_fault + '\n'
        # Several suites: the list beside the boot target (the writer removed any earlier one). Written here, by the
        # driver's own staging code, so tools deployed while a boot builds cannot change how it is staged.
        if mode == 'suite' and ',' in suite:
            files['suite-sequence'] = suite + '\n'
        # Clear a prior route when reusing a root for a suite without this facility.
        commands = ['rm /etc/breenix/evidence-route', 'rm /etc/breenix/screen-proof', 'rm /etc/breenix/screen-known',
                    'rm /etc/breenix/smb-test.cred', 'rm /etc/breenix/smb-test-server',
                    'rm /etc/breenix/desktop-suite',
                    'rm /etc/shares', 'rmdir /mnt/guskit-rw', 'rmdir /mnt/guskit-ro']
        smb_files = {}
        if init_desktop_selection(mode, suite, case):
            files['desktop-suite'] = 'gui-apps\n'
        smb_dirs = ('/mnt/guskit-rw', '/mnt/guskit-ro') if smb_gui_selection(mode, suite, case) else ()
        if smb_dirs or (mode == 'suite' and 'network-shares' in suite.split(',')):
            if smb_config is None:
                try:
                    if SMB_CONFIG_PATH.stat().st_mode & 0o777 != 0o600:
                        raise ValueError('SMB credential permissions')
                    smb_config = json.loads(SMB_CONFIG_PATH.read_text())
                except (OSError, ValueError):
                    raise ValueError('SMB suite staging needs the private host SMB handoff') from None
            smb = smb_config
            user, password, host, port = (smb.get(key, '') for key in
                ('SMB_TEST_USER', 'SMB_TEST_PASSWORD', 'SMB_TEST_HOST', 'SMB_TEST_PORT'))
            if (not user or not password or any(c in user + password for c in '\r\n\x00')
                    or not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9.-]{0,252}', host)
                    or not port.isdecimal() or not 1 <= int(port) <= 65535):
                raise ValueError('SMB suite staging needs private SMB test configuration')
            smb_files = {'/etc/breenix/smb-test.cred': (f'username={user}\npassword={password}\n', '0600'),
                         '/etc/breenix/smb-test-server': (f'{host} {port}\n', '0600')}
            if smb_dirs:
                smb_files['/etc/shares'] = (''.join(
                    f'//{host}/{share} /mnt/guskit-{share} smb credfile=/etc/breenix/smb-test.cred,port={port}\n'
                    for share in ('rw', 'ro')), '0644')
                commands.append('mkdir /mnt')
                for path in smb_dirs:
                    commands.extend([f'mkdir {path}', f'set_inode_field {path} mode 040755',
                                     f'set_inode_field {path} uid 0', f'set_inode_field {path} gid 0'])
            for path, (content, permissions) in smb_files.items():
                source = scratch / Path(path).name
                source.touch(mode=0o600)
                source.write_text(content)
                commands.extend([f'write {source} {path}', f'set_inode_field {path} mode 010{permissions}',
                                 f'set_inode_field {path} uid 0', f'set_inode_field {path} gid 0'])
        if screen_proof:
            files['screen-proof'] = 'on\n'
            digests = (screen_known or {}).get('digests', [])
            if not isinstance(digests, list) or len(digests) > 4096 or any(
                    not isinstance(value, str) or not re.fullmatch('[0-9a-f]{64}', value) for value in digests):
                raise ValueError('invalid screen-known digest list')
            files['screen-known'] = ''.join(value + '\n' for value in sorted(set(digests)))
        if gt710_upload and mode == 'suite' and ({'window-manager', 'ui-testing', 'gui-apps'} | ({'gpu', 'breengel'} if screen_proof else set())).intersection(suite.split(',')):
            files['evidence-route'] = gt710_upload + '\n'
        for name, text in files.items():
            source = scratch / name
            source.write_text(text)
            commands.extend([f'rm /etc/breenix/{name}', f'write {source} /etc/breenix/{name}'])
        if 'evidence-route' in files:
            commands.extend(['set_inode_field /etc/breenix/evidence-route mode 0100400',
                             'set_inode_field /etc/breenix/evidence-route uid 0',
                             'set_inode_field /etc/breenix/evidence-route gid 0'])
        if gt710_upload:
            commands.append('set_inode_field /etc/breenix/gt710-upload mode 0100400')
        commands.extend(['rm /etc/resolv.conf', 'symlink /etc/resolv.conf /proc/net/pnp'])
        commands.append('rm ' + OPERATOR_ACCOUNT)
        commands.append('rm ' + OPERATOR_FIXTURE)
        fixture = None
        if mode == 'suite' and 'users' in suite.split(',') and site.get(OPERATOR_USER_FIELD) and site.get(OPERATOR_KEY_FIELD):
            fixture = operator_fixture(site)
            source = scratch / 'operator-fixture'
            source.touch(mode=0o600)
            source.write_text(fixture)
            commands.extend([f'write {source} {OPERATOR_FIXTURE}', f'set_inode_field {OPERATOR_FIXTURE} mode 0100600',
                             f'set_inode_field {OPERATOR_FIXTURE} uid 0', f'set_inode_field {OPERATOR_FIXTURE} gid 0'])
        if operator is not None:
            source = scratch / 'operator-account'
            source.touch(mode=0o600)
            source.write_text(operator)
            commands.extend([f'write {source} {OPERATOR_ACCOUNT}', f'set_inode_field {OPERATOR_ACCOUNT} mode 0100600',
                             f'set_inode_field {OPERATOR_ACCOUNT} uid 0', f'set_inode_field {OPERATOR_ACCOUNT} gid 0'])
        if shadow is not None:
            source = scratch / 'shadow'
            source.touch(mode=0o600)
            source.write_text(shadow)
            commands.extend(['mkdir /root', 'set_inode_field /root mode 040700',
                             'set_inode_field /root uid 0', 'set_inode_field /root gid 0',
                             'rm /etc/shadow', f'write {source} /etc/shadow',
                             'set_inode_field /etc/shadow mode 0100600',
                             'set_inode_field /etc/shadow uid 0', 'set_inode_field /etc/shadow gid 0'])
        if power_token is not None:
            if not re.fullmatch(r'[a-f0-9]{64}', power_token):
                raise ValueError('invalid power-control token')
            source = scratch / 'power-token'
            source.touch(mode=0o600)
            source.write_text(power_token)
            commands.extend(['rm /etc/breenix/power-token', f'write {source} /etc/breenix/power-token',
                             'set_inode_field /etc/breenix/power-token mode 0100400',
                             'set_inode_field /etc/breenix/power-token uid 0',
                             'set_inode_field /etc/breenix/power-token gid 0'])
        migration_mounts = ()
        if mode in ('persistent-migrate', 'persistent-install'):
            migration_mounts = ('/migrate', '/migrate/system', '/migrate/home')
        if mode == 'persistent-migrate':
            migration_mounts += ('/migrate/ext2-system', '/migrate/ext2-home')
        commands.extend(f'mkdir {path}' for path in migration_mounts)
        script = scratch / 'commands'
        script.write_text('\n'.join(commands) + '\n')
        subprocess.run([debugfs, '-w', '-f', str(script), str(image)], check=True, capture_output=True)
        expected_target = ('suite ' + first + ' hostkeys ' + HOSTKEYS if mode == 'suite' else staged)
        if replug:
            expected_target += ' replug'
        if idle_minutes is not None:
            expected_target += f' idle={idle_minutes}'
        actual_target = subprocess.run([debugfs, '-R', 'cat /etc/breenix/boot-target', str(image)],
                                       check=True, capture_output=True).stdout
        if actual_target != (expected_target + '\n').encode():
            raise ValueError('RAM-disk boot target readback differs')
        for path in migration_mounts:
            output = subprocess.check_output([debugfs, '-R', f'stat {path}', str(image)],
                                             stderr=subprocess.PIPE)
            if not re.search(rb'^Inode: +[0-9]+ +Type: directory\b', output):
                raise ValueError('migration test root is missing mount point ' + path)
        for name, text in files.items():
            result = subprocess.run([debugfs, '-R', f'cat /etc/breenix/{name}', str(image)],
                                    check=True, capture_output=True)
            if result.stdout != text.encode():
                raise ValueError('RAM-disk boot configuration readback differs')
        for path, (content, permissions) in smb_files.items():
            readback = subprocess.run([debugfs, '-R', f'cat {path}', str(image)],
                                      check=True, capture_output=True).stdout
            stat = subprocess.run([debugfs, '-R', f'stat {path}', str(image)],
                                  check=True, capture_output=True).stdout
            if (readback != content.encode() or ('Mode:  ' + permissions).encode() not in stat
                    or not re.search(rb'User:\s+0\s+Group:\s+0', stat)):
                raise ValueError('staged SMB fixture bytes or permissions differ')
        for path in smb_dirs:
            stat = subprocess.run([debugfs, '-R', f'stat {path}', str(image)],
                                  check=True, capture_output=True).stdout
            if (b'Type: directory' not in stat or b'Mode:  0755' not in stat
                    or not re.search(rb'User:\s+0\s+Group:\s+0', stat)):
                raise ValueError('staged SMB mount directory or permissions differ')
        for path in ('/etc/breenix/smb-test.cred', '/etc/breenix/smb-test-server',
                     *(() if 'desktop-suite' in files else ('/etc/breenix/desktop-suite',)),
                     '/etc/shares', '/mnt/guskit-rw', '/mnt/guskit-ro'):
            if path not in smb_files and path not in smb_dirs:
                stat = subprocess.run([debugfs, '-R', f'stat {path}', str(image)],
                                      check=True, capture_output=True).stdout
                if b'Inode:' in stat:
                    raise ValueError('stale SMB fixture remains on reused root')
        if shadow is not None:
            home = subprocess.run([debugfs, '-R', 'stat /root', str(image)], check=True, capture_output=True).stdout
            if (b'Type: directory' not in home or b'Mode:  0700' not in home
                    or not re.search(rb'User:\s+0\s+Group:\s+0', home)):
                raise ValueError('console home directory or permissions differ')
            readback = subprocess.run([debugfs, '-R', 'cat /etc/shadow', str(image)], check=True, capture_output=True)
            stat = subprocess.run([debugfs, '-R', 'stat /etc/shadow', str(image)], check=True, capture_output=True).stdout
            if (readback.stdout != shadow.encode() or b'Mode:  0600' not in stat
                    or not re.search(rb'User:\s+0\s+Group:\s+0', stat)):
                raise ValueError('console shadow bytes or permissions differ')
            for program in ('getty', 'login'):
                installed = scratch / program
                subprocess.run([debugfs, '-R', f'dump /bin/{program} {installed}', str(image)], check=True, capture_output=True)
                if not installed.is_file() or installed.read_bytes()[:4] != b'\x7fELF':
                    raise ValueError('console login program is missing')
        staged = subprocess.run([debugfs, '-R', 'cat ' + OPERATOR_ACCOUNT, str(image)], check=True, capture_output=True).stdout
        if staged != (operator or '').encode():
            raise ValueError('staged operator account readback differs')
        staged = subprocess.run([debugfs, '-R', 'cat ' + OPERATOR_FIXTURE, str(image)], check=True, capture_output=True).stdout
        if staged != (fixture or '').encode():
            raise ValueError('staged operator fixture readback differs')
        if fixture is not None:
            stat = subprocess.run([debugfs, '-R', 'stat ' + OPERATOR_FIXTURE, str(image)], check=True, capture_output=True).stdout
            if b'Mode:  0600' not in stat or not re.search(rb'User:\s+0\s+Group:\s+0', stat):
                raise ValueError('staged operator fixture permissions differ')
        if operator is not None:
            stat = subprocess.run([debugfs, '-R', 'stat ' + OPERATOR_ACCOUNT, str(image)], check=True, capture_output=True).stdout
            if b'Mode:  0600' not in stat or not re.search(rb'User:\s+0\s+Group:\s+0', stat):
                raise ValueError('staged operator account permissions differ')
        resolver = subprocess.run([debugfs, '-R', 'stat /etc/resolv.conf', str(image)],
                                  check=True, capture_output=True).stdout
        if b'Type: symlink' not in resolver or b'"/proc/net/pnp"' not in resolver:
            raise ValueError('RAM-disk resolver does not name the live DHCP configuration')
        binaries = [f'/sbin/suite-{each}' for each in suite.split(',')] if mode == 'suite' else \
            [{'probe': '/sbin/probe'}.get(mode, '/sbin/init')]
        if mode == 'suite' and 'gui-apps' in suite.split(','):
            binaries.append('/sbin/init')
        for binary in binaries:
            installed = scratch / 'pid1'
            installed.unlink(missing_ok=True)
            subprocess.run([debugfs, '-R', f'dump {binary} {installed}', str(image)],
                           check=True, capture_output=True)
            if not installed.is_file() or installed.read_bytes()[:4] != b'\x7fELF':
                raise ValueError('RAM disk has no selected PID 1 ELF')
    facts = {'mode': mode, 'suite': suite or None, 'siteFields': len(lines), 'writerSha256': writer_hash}
    if mode == 'suite' and (transfer_fixture.selected(suite) or (
            case is None and install is None and transfer_fixture.toolchain_selected(suite))):
        uid = site.get(OPERATOR_UID_FIELD, '').strip()
        if not re.fullmatch(r'[0-9]{4,5}', uid) or int(uid) not in OPERATOR_UIDS:
            raise ValueError('transfer fixture needs an ordinary OPERATOR_UID')
        config = operator_fixture(site) + f'uid {uid}\npeer {transfer_fixture.metal_peer(site)}\n'
        transfer_fixture.stage(image, debugfs, settings=config)
    if root_fs == 'breenfs':
        facts.update(convert_breenfs(image, Path(tools_dir), debugfs))
    if operator is not None:
        facts['operatorAccountSha256'] = hashlib.sha256(operator.encode()).hexdigest()
    if mode == 'console':
        facts['consoleIdentity'] = console_identity(site)
    if account is not None:
        facts['consoleAccount'] = account
    if install:
        facts['diskWrite'] = write_install_record(image, install, install_partition)
    return facts
