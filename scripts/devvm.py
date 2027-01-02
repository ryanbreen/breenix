#!/usr/bin/env python3
"""The persistent ARM64 development VM (docs/dev-vm.md).

The image, launch and stop all come from scripts/vm-persistent.sh. This adds
what a machine someone works on needs and a suite boot must not have: BreenFS
disks that outlive a stop, 4 GiB of memory, a fixed loopback SSH port, a host
key known before the first login and a launcher detached from its shell.

  devvm.sh build --toolchain VERSION [--wonderland W] [--guskit W]
                                       build the disks (VERSION: a staged <out>/<id>), with the
                                       commands of a Wonderland branch, commit, or path (main),
                                       Gus Kit from one of its own, and the libraries that draw
                                       from the commit of BreenGL that breengel.toml names
  devvm.sh kernel                      build this checkout's kernel for the VM's next start
  devvm.sh upgrade --sha COMMIT [--wonderland W] [--guskit W]
                                       replace the stopped VM's system and kernel, keeping home
  devvm.sh start [--no-display] [--collab-host PORT | --no-collab-host] [--resolution WxH[@SCALE]]
                                       boot, detached, and wait for SSH, in a window that fills
                                       the screen, or shows WxH pixels; PORT of every interface
                                       goes to Gus Kit, or 7890 if it is free, unless
                                       --no-collab-host
  devvm.sh provision --toolchain VERSION
                                       install, try, and select the toolchain, and make btest's account
  devvm.sh send --host HOST | --home DIR
                                       copy the stopped VM, its scripts and QEMU to another Mac
  devvm.sh receive --from DIR          on that Mac: install what send staged, keeping /home
  devvm.sh status | ssh [COMMAND] | stop [--force]
"""
import argparse
from contextlib import contextmanager
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import uuid

ROOT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(ROOT / name) for name in ('scripts', 'scripts/devbox', 'scripts/metal')]
import devvm_share  # noqa: E402
import mac_screen  # noqa: E402
from metal_persist import intent  # noqa: E402
import programs_first  # noqa: E402
import toolchain  # noqa: E402
import vm_site  # noqa: E402

LAUNCHER = ROOT / 'scripts/vm-persistent.sh'
ALIAS = 'arm64-dev'
PORT = 2222
MEMORY_MIB = 4096
SYSTEM_BYTES = 16 << 30
HOME_BYTES = 64 << 30
READY_SECONDS = 300
TOOLCHAINS = '/opt/breenix/rust'
# init copies the machine's own host key from here into /etc/ssh (ssh/machine_state.rs).
HOST_KEYS = '/.breenix-shared/etc/ssh'
# A line here replaces the account's line in /etc/shadow at the next boot, once (ssh/machine_state.rs).
STAGED_SHADOW = '/.breenix-shared/etc/shadow'
# Gus Kit's collaboration port in the guest (docs/guskit-sharing.md in its repository).
COLLAB_PORT = 7890
# Where send puts things on the other Mac, relative to its home: the VM in aarch64/ (this
# script's default directory there), the scripts that run it in breenix/, staging in incoming/.
TARGET = 'Library/Caches/breenix-devvm'
# A VM outside the default directory records the site file it was built from here.
SITE_RECORD = 'build-site'


def default_base():
    return (Path.home() / 'Library/Caches/breenix-devvm/aarch64').resolve()


def named_site(vm):
    """The site file a build or upgrade of this VM reads, or None for the default one.

    The default VM is the operator's own and may use the default site. Any other directory holds a VM
    for another login, so BREENIX_VM_SITE must name its site: falling back would stage the operator's."""
    named = os.environ.get('BREENIX_VM_SITE')
    if vm.base == default_base():
        return Path(named).resolve() if named else None
    if not named:
        raise ValueError(f'{vm.base} is not the default VM: set BREENIX_VM_SITE to the site file it is built from')
    return Path(named).resolve()


def recorded_site(vm):
    record = vm.base / SITE_RECORD
    if not record.exists():
        raise ValueError(f'{vm.base} does not record the site file it was built from; rebuild it with build')
    return Path(record.read_text().strip())


class DevVm:
    def __init__(self, base, port=PORT):
        self.base = Path(base).resolve()
        self.port = port
        self.run = self.base / 'vm'
        self.ssh_config = self.base / 'ssh_config'
        self.known_hosts = self.base / 'known_hosts'
        self.launcher_pid = self.base / 'launcher.pid'
        self.qemu_pid = self.base / 'qemu.pid'
        self.log = self.base / 'launch.log'
        self.queued = self.run / 'queued'
        # The copy QEMU starts from, and the digest of the last one that answered over SSH.
        self.boot_kernel = self.run / 'boot-kernel'
        self.kernel_booted = self.run / 'kernel-booted'

    @contextmanager
    def changing(self):
        self.base.mkdir(mode=0o700, parents=True, exist_ok=True)
        with (self.base / 'control.lock').open('a') as handle:
            fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
            yield

    def launchers(self):
        # Include the slot supervisor and its worker even if the original
        # foreground handle died before it could publish launcher.pid.
        needle = f'/vm-persistent.sh qemu boot --run-dir {self.run} '
        return {pid for pid, command in self.processes() if needle in command + ' '}

    def require_stopped(self):
        self.require_built()
        if self.qemu() is not None or self.launchers():
            raise ValueError('the dev VM is already running or starting')
        lock = self.run / 'boot.lock'
        if lock.exists():
            if self.launcher_pid.exists():
                pid = int(self.launcher_pid.read_text())
                if pid <= 0:
                    raise ValueError('invalid launcher pid')
                try:
                    os.kill(pid, 0)
                except ProcessLookupError:
                    pass
                else:
                    raise ValueError('the recorded launcher is still alive')
            lock.rmdir()

    def require_built(self):
        if not (self.run / '.breenix-vm-keep').exists():
            raise ValueError(f'no dev VM in {self.base}; run devvm.sh build first')

    def processes(self):
        listing = subprocess.run(['ps', '-axww', '-o', 'pid=,command='], check=True,
                                 capture_output=True, text=True).stdout
        for line in listing.splitlines():
            pid, _, command = line.strip().partition(' ')
            yield int(pid), command

    def qemu(self):
        """The pid of the QEMU serving this VM, found by its own QMP socket argument."""
        return self.qemu_process()[0]

    def qemu_process(self):
        for pid, command in self.processes():
            if f'unix:{self.run}/qmp.sock,' in command:
                return pid, command
        return None, ''

    def guest(self, command, **options):
        return subprocess.run(['/usr/bin/ssh', '-F', self.ssh_config, '-T', '-o', 'BatchMode=yes', ALIAS, command],
                              stdin=subprocess.DEVNULL, **options)

    def write_connection(self, user, public_key, directory=None):
        directory = directory or self.base
        kind, key = public_key.split()[:2]
        (directory / self.known_hosts.name).write_text(f'{ALIAS} {kind} {key}\n')
        (directory / self.ssh_config.name).write_text(
            f'Host {ALIAS}\n  HostName 127.0.0.1\n  Port {self.port}\n  User {user}\n'
            f'  HostKeyAlias {ALIAS}\n  UserKnownHostsFile "{self.known_hosts}"\n'
            '  GlobalKnownHostsFile /dev/null\n  StrictHostKeyChecking yes\n')

    def ssh_command(self):
        return f'ssh -F {self.ssh_config} {ALIAS}'


def debugfs(image, command, write=False):
    tool, = toolchain.require_e2fsprogs('debugfs')
    return subprocess.run([tool, *(['-w'] if write else []), '-R', command, image],
                          check=True, capture_output=True, text=True).stdout


def stage_host_key(image):
    """Give the machine a host key now, so the first login can check it. Returns the public line."""
    with tempfile.TemporaryDirectory(prefix='devvm-key-', dir=image.parent) as scratch:
        key = Path(scratch) / 'ssh_host_ed25519_key'
        subprocess.run(['ssh-keygen', '-q', '-t', 'ed25519', '-N', '', '-C', 'root@breenix', '-f', key], check=True)
        debugfs(image, f'mkdir {HOST_KEYS}', True)
        for path, kind, mode in ((HOST_KEYS, '04', '0700'), (f'{HOST_KEYS}/{key.name}', '010', '0600'),
                                 (f'{HOST_KEYS}/{key.name}.pub', '010', '0644')):
            if path != HOST_KEYS:
                debugfs(image, f'write {Path(scratch) / Path(path).name} {path}', True)
            for field, value in (('mode', kind + mode), ('uid', 0), ('gid', 0)):
                debugfs(image, f'set_inode_field {path} {field} {value}', True)
            # debugfs reports success even when a command fails.
            if f'Mode:  {mode}' not in debugfs(image, f'stat {path}'):
                raise ValueError(f'host key staging failed for {path}')
        for name in (key.name, key.name + '.pub'):
            if debugfs(image, f'cat {HOST_KEYS}/{name}') != (Path(scratch) / name).read_text():
                raise ValueError(f'host key staging readback differs for {name}')
        return key.with_suffix('.pub').read_text()


def disk_reader(image, environment, purpose):
    """What gives the text of a file on the system disk of a stopped VM, or None if it is not there.
    `purpose` goes into the message when the disk cannot be read."""
    crate = ROOT / 'tools/breenfs'
    subprocess.run(['cargo', 'build', '--quiet', '--release', '--locked', '--manifest-path', crate / 'Cargo.toml',
                    '--bin', 'breenfs-extract'], check=True, env=environment)

    def extract(command, path):
        result = subprocess.run([crate / 'target/release/breenfs-extract', image, command, path], capture_output=True)
        if result.returncode:
            raise ValueError(f'cannot read {path} in {image}, so {purpose}: '
                             f'{result.stderr.decode(errors="replace").strip()}')
        return result.stdout.decode()

    def exists(path):
        # Each line of ls is a kind and the path in hexadecimal.
        parent = str(Path(path).parent)
        return path == '/' or exists(parent) and path.encode().hex() in [
            line.split('\t')[1] for line in extract('ls', parent).splitlines()]

    return lambda path: extract('cat', path) if exists(path) else None


def password_entry(image, user, environment):
    """The account's shadow line on the system disk of a stopped VM, for its next system disk.

    It is the line that waits for the first boot, where init takes it away (f991c2ebb903), or else the
    machine's own. None if there is neither.
    The line is a secret: no message, file, or report here shows it."""
    text = disk_reader(image, environment, f'the password of {user} would be lost')

    def entry(path):
        lines = [line for line in (text(path) or '').splitlines() if line.split(':')[0] == user]
        if lines and (len(lines) != 1 or lines[0].count(':') != 8):
            raise ValueError(f'{path} in {image} has no valid line for {user}')
        return lines[0] if lines else None

    return entry(STAGED_SHADOW) or entry('/etc/shadow')


def stage_password(image, line):
    """Give the account of this shadow line that password at the first boot of the image."""
    with tempfile.TemporaryDirectory(prefix='devvm-shadow-', dir=image.parent) as scratch:
        staged = Path(scratch) / 'shadow'
        with os.fdopen(os.open(staged, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), 'w') as output:
            output.write(line + '\n')
        debugfs(image, f'rm {STAGED_SHADOW}', True)
        debugfs(image, f'write {staged} {STAGED_SHADOW}', True)
    for field, value in (('mode', '0100600'), ('uid', 0), ('gid', 0)):
        debugfs(image, f'set_inode_field {STAGED_SHADOW} {field} {value}', True)
    if (debugfs(image, f'cat {STAGED_SHADOW}') != line + '\n'
            or 'Mode:  0600' not in debugfs(image, f'stat {STAGED_SHADOW}')):
        raise ValueError('password staging failed')


def boot_intent(volumes):
    """Both BreenFS volumes by UUID, read-write. The kernel takes a BreenFS /home from an intent only.

    It lets the persistent target write /home and refuses that to any other; the boot mode stays desktop.
    """
    return intent('persistent', mounts=[(volumes['breenfs-system'], '/', True), (volumes['breenfs-home'], '/home', True)],
                  mount_guids=volumes)


def home_volume(run):
    """The UUID of the home volume that a run's boot intent mounts."""
    mounts = (Path(run) / 'boot-intent').read_text().splitlines()
    home_id, = [line.split()[1] for line in mounts if line.endswith(' /home rw')]
    return str(uuid.UUID(home_id))


def build(vm, version, wonderland=None, guskit=None):
    if vm.run.exists():
        raise ValueError(f'{vm.run} holds the dev VM already; its disks are not rebuilt in place')
    path = named_site(vm)
    with vm.changing():
        if vm.base != default_base():
            # Written before the disks, so no VM here lacks it.
            (vm.base / SITE_RECORD).write_text(f'{path}\n')
        site = assemble(vm, version, path=path, wonderland=wonderland, guskit=guskit)
    if vm.base != default_base():
        # A VM built in another directory, such as one for another Mac, is not bdev's arm64-dev.
        print(f'built {vm.run}')
        return
    hosts = host_config()
    write_host_config(vm, site['OPERATOR_USER'], hosts)
    print(f'built {vm.run}; bdev reads {hosts}')


def host_config():
    return Path.home() / '.config/breenix-devbox' / f'{ALIAS}.json'


def write_host_config(vm, user, hosts):
    """Name the image's btest, which upgrades and `bdev sync-userland` keep current.

    Configurations used to name a copy built by hand in /home. Those two do not refresh it,
    so it rejects suites written for a newer btest. Other settings are left as they are.
    """
    home = f'/home/{user}'
    if hosts.exists():
        config = json.loads(hosts.read_text())
        if config.get('btest_path') != f'{home}/bin/btest':
            return
    else:
        hosts.parent.mkdir(parents=True, exist_ok=True)
        config = {'host': ALIAS, 'ssh_config': str(vm.ssh_config), 'source': f'{home}/src/breenix',
                  'cache': f'{home}/.cache/btest'}
    hosts.write_text(json.dumps({**config, 'btest_path': '/usr/bin/btest'}, indent=2) + '\n')


def upgrade(vm, sha, wonderland=None, guskit=None):
    path = named_site(vm)
    if vm.base != default_base() and recorded_site(vm) != path:
        raise ValueError(f'BREENIX_VM_SITE names {path}, but {vm.base} was built from {recorded_site(vm)}')
    with vm.changing():
        vm.require_stopped()
        commit = subprocess.check_output(['git', 'rev-parse', '--verify', '--end-of-options', sha + '^{commit}'],
                                         cwd=ROOT, text=True).strip()
        selection = vm.run / 'toolchain-path'
        if selection.exists():
            version = Path(selection.read_text().strip())
        else:
            versions = list((vm.base / 'toolchain').glob('aarch64-*/MANIFEST.json'))
            if len(versions) != 1:
                raise ValueError('expected one staged ARM64 toolchain under toolchain/')
            version = versions[0].parent
        site = assemble(vm, version, commit, path, wonderland, guskit)
        if vm.base == default_base():
            write_host_config(vm, site['OPERATOR_USER'], host_config())
        print(f'upgraded to {commit}; start and provision with --toolchain {version}')


def build_environment():
    return {name: value for name, value in os.environ.items()
            if name not in ('CARGO_TARGET_DIR', 'CARGO_BUILD_TARGET_DIR', 'BREENFS_TOOLS_DIR')}


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def programs_reach(vm):
    """Refuse this checkout's kernel if the VM's programs are too old for it. For a stopped VM its disk says what bdev
    sent."""
    oldest = programs_first.needed()
    if oldest is None:
        return
    now = programs_first.commit_of((vm.run / 'kernel').read_bytes())
    disk = (vm.run / 'source-commit').read_text().strip()
    if now and programs_first.needed(now) == oldest:
        return
    if vm.qemu() is None:
        text = disk_reader(vm.run / 'system.img', build_environment(), 'which programs the VM has is not known')
        programs_first.require(lambda command: programs_first.of_disk(text), disk=disk)
    else:
        programs_first.require(lambda command: vm.guest(command, stdout=subprocess.PIPE).stdout, disk=disk)


def kernel(vm):
    """Build this checkout's kernel and give it to the VM, whose next start boots it. The disks stay.

    source-commit goes on naming the commit of the system disk. The running kernel names its own in
    /proc/version. The VM may run meanwhile, because QEMU starts from its launcher's private copy.

    kernel.previous keeps the last kernel that start reached over SSH. A swap after one that did not
    boot leaves it alone. The first swap of a VM with no such record keeps the kernel it replaces."""
    vm.require_built()
    programs_reach(vm)
    if (ROOT / 'breengel').is_symlink():
        # It can stay at another BreenGL, which it says. The kernel's version says -dirty then.
        subprocess.run([ROOT / 'scripts/lanes.py', 'named', '--place'])
    subprocess.run(['cargo', 'build', '--release', '--target', 'aarch64-breenix-kernel.json',
                    '-Z', 'build-std=core,alloc', '-Z', 'build-std-features=compiler-builtins-mem',
                    '-p', 'kernel', '--bin', 'kernel-aarch64'], check=True, cwd=ROOT, env=build_environment())
    with vm.changing():
        current, previous, staged = (vm.run / name for name in ('kernel', 'kernel.previous', 'kernel.new'))
        booted = vm.kernel_booted.exists() and vm.kernel_booted.read_text() == digest(vm.boot_kernel)
        if booted or not previous.exists():
            shutil.copyfile(vm.boot_kernel if booted else current, staged)
            staged.replace(previous)
        shutil.copyfile(ROOT / 'target/aarch64-breenix-kernel/release/kernel-aarch64', staged)
        staged.replace(current)
    print(f'the next start boots this kernel; stop and start the VM. If it does not boot: '
          f'stop --force, cp {previous} {current}, start')


def assemble(vm, version, commit=None, path=None, wonderland=None, guskit=None):
    site = vm_site.load_site(path)
    # Read before the long build, so a bad share file fails at once.
    share = devvm_share.load(site)
    environment = build_environment()
    # Homebrew keeps e2fsprogs off PATH, and the image builders look it up there.
    e2fsprogs, = toolchain.require_e2fsprogs('debugfs')
    environment['PATH'] += f':{Path(e2fsprogs).parent}'
    # Unwind on a hangup or a kill too, so no account file or host key is left behind.
    for signum in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(signum, lambda number, _: sys.exit(128 + number))
    toolchain.verify_version(version)
    # Read before the long build, so a disk that cannot be read fails at once.
    password = password_entry(vm.run / 'system.img', site['OPERATOR_USER'], environment) if commit else None
    with tempfile.TemporaryDirectory(prefix='building-', dir=vm.base) as private:
        scratch = Path(private)
        staging = scratch / 'run'
        source = ROOT
        if commit and commit != subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=ROOT, text=True).strip():
            # Build other revisions without changing the caller's checkout.
            source = scratch / 'source'
            subprocess.run(['git', 'clone', '--local', '--no-checkout', '--shared', ROOT, source], check=True)
            subprocess.run(['git', '-C', source, 'checkout', '--detach', commit], check=True)
            # The pinned standard library is ignored by git. Keep its
            # relative paths rooted in the selected revision's own libs/.
            fork = Path(environment.pop('BREENIX_RUST_FORK_LIBRARY', ROOT / 'rust-fork/library')).parent
            if (fork / '.rust-fork-snapshot.json').exists():
                for suffix in ('', '-hosted'):
                    shutil.copytree(fork.with_name(fork.name + suffix), source / ('rust-fork' + suffix))
            else:
                subprocess.run([source / 'scripts/rust-fork.sh', 'snapshot', fork, source / 'rust-fork'],
                               check=True)
            subprocess.run([source / 'scripts/rust-fork.sh', 'verify'], env=environment, check=True)
        for repository, link, name in (('wonderland', 'userland', wonderland), ('guskit', 'guskit', guskit),
                                       ('breengel', 'breengel', None)):
            if (source / link).is_symlink():
                subprocess.run([source / 'scripts/lanes.py', repository, *([] if name is None else [name])], check=True)
            elif name is not None:
                sys.exit(f'{commit or "this Breenix"} is from before --{repository}, so it cannot take {name}')
        account = scratch / 'account'
        subprocess.run([sys.executable, ROOT / 'scripts/vm_site.py', 'operator-account', '--out', account], check=True,
                       env=dict(os.environ, BREENIX_VM_SITE=str(path)) if path else None)
        launcher = LAUNCHER if source == ROOT else source / 'scripts/vm-persistent.sh'
        with subprocess.Popen([launcher, 'qemu', 'build', '--run-dir', staging, '--operator-account', account],
                              env=environment, cwd=source, start_new_session=True) as builder:
            try:
                if builder.wait():
                    raise subprocess.CalledProcessError(builder.returncode, builder.args)
            except BaseException:
                if builder.poll() is None:
                    os.killpg(builder.pid, signal.SIGTERM)
                raise
        account.unlink()
        if commit and json.loads((staging / 'build.json').read_text())['commit'] != commit:
            raise ValueError('source build differs from requested commit')
        key = finish_build(staging, version, vm, environment, bool(commit), source, share, password)
        (staging / 'toolchain-path').write_text(str(version) + '\n')
        vm.write_connection(site['OPERATOR_USER'], key, scratch)
        # Finish the small rename transaction before unwinding a signal.
        blocked = signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGINT, signal.SIGHUP, signal.SIGTERM})
        try:
            publish(vm, scratch, staging, commit)
        finally:
            signal.pthread_sigmask(signal.SIG_SETMASK, blocked)
    return site


def publish(vm, scratch, staging, upgrading):
    # Backups stay outside auto-cleaned scratch until publication succeeds.
    previous = vm.base / 'previous'
    previous.mkdir(mode=0o700)
    moved = []
    try:
        for source, dest in ((staging, vm.run), (scratch / 'known_hosts', vm.known_hosts),
                             (scratch / 'ssh_config', vm.ssh_config)):
            if dest.exists():
                if dest == vm.run and not upgrading:
                    raise ValueError('a dev VM already exists')
                backup = previous / dest.name
                dest.rename(backup)
                moved.append((backup, dest))
            source.rename(dest)
            moved.append((dest, source))
    except BaseException:
        for source, dest in reversed(moved):
            source.rename(dest)
        previous.rmdir()
        raise
    shutil.rmtree(previous)


def finish_build(run, version, vm, environment, upgrading, source, share=None, password=None):
    """Turn a sealed source build into the dev VM's own disks."""
    commit = json.loads((run / 'build.json').read_text())['commit']
    system, home = run / 'system.img', run / 'home.img'
    toolchain.release(version, system, 'aarch64')
    public_key = stage_host_key(system)
    devvm_share.stage(system, share, debugfs)
    if password:
        stage_password(system, password)
    # The BreenFS volume takes the length of the image it is made from.
    with system.open('r+b') as image:
        image.truncate(SYSTEM_BYTES)
    volumes = {'breenfs-system': str(uuid.uuid4()), 'breenfs-home': str(uuid.uuid4())}
    bare = {role: name.replace('-', '') for role, name in volumes.items()}
    converted = run / 'system.breenfs'
    subprocess.run([source / 'scripts/create-breenfs-root.sh', system, converted, bare['breenfs-system']],
                   check=True, env=environment)
    converted.replace(system)
    home.unlink()
    if upgrading:
        volumes['breenfs-home'] = home_volume(vm.run)
        home.hardlink_to(vm.run / 'home.img')
    else:
        subprocess.run([ROOT / 'tools/breenfs/target/release/breenfs-mkfs', '--uuid', bare['breenfs-home'],
                        '--size', str(HOME_BYTES), home], check=True)
        home.chmod(0o600)
    (run / 'boot-intent').write_bytes(boot_intent(volumes))
    for name in ('breenfs-system.img', 'breenfs-home.img', 'test-root.img', 'volume-guids.json'):
        (run / name).unlink()
    system.chmod(0o600)
    # The disks no longer match the source build, so seal them as an imported
    # run: not evidence, and free to change between boots.
    subprocess.run([sys.executable, ROOT / 'scripts/vm-artifacts.py', 'seal', ROOT, run, ''], check=True)
    (run / 'source-commit').write_text(commit + '\n')
    # Checkouts older than this marker refuse the run instead of deleting it.
    (run / '.breenix-vm-persistent').unlink()
    (run / '.breenix-vm-keep').touch()
    return public_key


def ssh_answers(port):
    try:
        with socket.create_connection(('127.0.0.1', port), timeout=2) as connection:
            return connection.recv(4) == b'SSH-'
    except OSError:
        return False


def collab_trouble(vm, port):
    """Why Gus Kit cannot have that port of the host, if it cannot."""
    # Both probes in start would pass, since each closes before the next, and QEMU would get two forwards.
    if port == vm.port:
        return f'port {port} is the SSH port'
    with socket.socket() as probe:
        # As QEMU binds it: a connection of the last run that still ends is in nobody's way.
        probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        try:
            probe.bind(('0.0.0.0', port))
        except OSError as error:
            return f'port {port} cannot be bound: {error} (lsof -nP -iTCP:{port} -sTCP:LISTEN says what has it)'
    return None


def start(vm, display=True, collab_port=None, resolution=None, collab_asked=True):
    """Boot the VM. A collab_port forwards that host port, on every interface, to Gus Kit's 7890.
    Unless somebody asked for that port, the VM starts without it when it is taken, and start says so.

    Its window shows a guest of that resolution, or else of the one that fills the screen. If the
    screen cannot be read, the guest has its own 2560x1600. The window of the default VM says
    Breenix, and Command C and V go across its edge (docs/gui/shared-clipboard.md)."""
    command = [LAUNCHER, 'qemu', 'boot', '--run-dir', vm.run.resolve(), '--mode', 'desktop',
               '--memory-mib', str(MEMORY_MIB), '--ssh-port', str(vm.port)]
    if not display:
        command.append('--no-display')
    else:
        # The machine somebody works on. Any other is a builder's, which leaves the Mac's clipboard alone.
        command += (['--title', 'Breenix', '--share-clipboard'] if vm.base == default_base() else
                    ['--title', 'Test: VM ' + re.sub(r'[^\w.-]', '-', vm.base.name, flags=re.ASCII)])
        if resolution := resolution or mac_screen.window_resolution():
            command += ['--resolution', resolution]
    if collab_port is not None:
        if not 1 <= collab_port <= 65535:
            raise ValueError('--collab-host needs a port from 1 to 65535')
    with vm.changing():
        vm.require_stopped()
        # Refuse an occupied port before launching.
        with socket.socket() as probe:
            probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            probe.bind(('127.0.0.1', vm.port))
        trouble = None if collab_port is None else collab_trouble(vm, collab_port)
        if trouble and collab_asked:
            raise ValueError(f'{trouble}. Start with another --collab-host PORT, or with --no-collab-host')
        if collab_port is not None and not trouble:
            command += ['--collab-port', str(collab_port)]
        vm.queued.touch()
        # Its own session, so it outlives the terminal that started it.
        with vm.log.open('wb') as log:
            launcher = subprocess.Popen(command, cwd=ROOT, stdin=subprocess.DEVNULL, stdout=log,
                                        stderr=subprocess.STDOUT, start_new_session=True,
                                        env=dict(os.environ, BREENIX_DEVVM_QUEUE='1'))
        vm.launcher_pid.write_text(f'{launcher.pid}\n')
    deadline = time.monotonic() + READY_SECONDS
    while not ssh_answers(vm.port):
        if launcher.poll() is not None:
            said = vm.log.read_text(errors='replace').splitlines() or ['it said nothing']
            raise ValueError(f'the launcher exited with {launcher.returncode}: {said[-1]} (see {vm.log})')
        if time.monotonic() > deadline:
            waiting = 'the guest has not answered' if vm.qemu() else 'QEMU has not started'
            raise ValueError(f'{waiting} after {READY_SECONDS} s; see {vm.log}')
        time.sleep(0.5)
    pid = vm.qemu()
    try:
        if pid is None or vm.guest('/bin/true', capture_output=True, timeout=15).returncode:
            raise ValueError('SSH did not verify the dev VM with its pinned host key')
    except (ValueError, OSError, subprocess.SubprocessError):
        launcher.terminate()
        launcher.wait()
        raise
    vm.kernel_booted.write_text(digest(vm.boot_kernel))
    vm.qemu_pid.write_text(f'{pid}\n')
    status(vm)
    if trouble:
        print(f'devvm: nobody can join the drawings of this VM\'s Gus Kit: {trouble}. For that, stop the VM, free the '
              'port or choose another with --collab-host PORT, and start again', file=sys.stderr)


def stop(vm, force=False):
    vm.require_built()
    with vm.changing():
        stop_locked(vm, force)


def stop_locked(vm, force):
    if vm.qemu() is None:
        if not vm.launcher_pid.exists():
            raise ValueError('the dev VM is not running')
        pid = int(vm.launcher_pid.read_text())
        if pid not in vm.launchers():
            raise ValueError('the dev VM is not running')
        # A missing marker means the launcher won the unlink race
        # and could already have a guest. Leave that supervisor alone.
        try:
            vm.queued.unlink()
        except FileNotFoundError:
            raise ValueError('the dev VM is starting; stop it once the guest is up') from None
        os.kill(pid, signal.SIGTERM)
        message = 'cancelled the start'
    else:
        # Quitting QEMU is a power cut to the guest: write its files back first.
        if not force and vm.guest('/usr/bin/sync').returncode != 0:
            raise ValueError('the guest could not sync its disks, so it was left running; '
                             'stop --force quits without the sync')
        subprocess.run([LAUNCHER, 'qemu', 'stop', '--run-dir', vm.run, '--keep'], check=True)
        message = 'stopped; the disks are kept'

    # The worker drops boot.lock before its supervisor exits. Both must
    # be gone for the next start or upgrade to pass require_stopped().
    deadline = time.monotonic() + 10
    while vm.launchers():
        if time.monotonic() >= deadline:
            raise ValueError('the dev VM launcher has not exited after 10 seconds')
        time.sleep(0.1)
    for path in (vm.launcher_pid, vm.qemu_pid):
        path.unlink(missing_ok=True)
    print(message)


def status(vm):
    vm.require_built()
    pid, command = vm.qemu_process()
    if pid is None:
        print(f'stopped; start it with scripts/devvm.sh start ({vm.run})')
        return False
    print(f'running: QEMU pid {pid}, nice {os.getpriority(os.PRIO_PROCESS, pid)}, 127.0.0.1:{vm.port} -> guest 22')
    # Read the forward from QEMU's own arguments, so the line shows what is live.
    forward = re.search(rf'hostfwd=tcp:0\.0\.0\.0:(\d+)-:{COLLAB_PORT}\b', command)
    if forward:
        print(f'collaboration: 0.0.0.0:{forward[1]} -> guest {COLLAB_PORT} '
              "(docs/guskit-sharing.md in Gus Kit's repository says who is let in)")
    else:
        print('collaboration: off')
    print(vm.ssh_command())
    return True


OPERATOR_RESET = 'operator-first-boot-reset'
# bdm reads the account once, when it shows the login screen, so it has to start again after the
# reset; init restarts it. A guest without a desktop has no bdm.
RESTART_LOGIN = 'pids=$(pidof bdm); case $? in 0) kill -TERM $pids ;; 1) ;; *) exit 1 ;; esac'


def reset_operator_once(vm, user, uid):
    """Set the operator's password field to the install lock `!`, once per VM directory.

    DEV-556 Q3: the operator chooses this account's password at the login screen's first-boot
    form (docs/users/login.md, "First boot"), which appears only for an empty field or exactly
    `!`. passwd -d and then passwd -l leave exactly `!`, and restarting bdm brings the form (ruling
    DEV-657(6)), ending any desktop session of the moment. The marker lives in the VM directory,
    which upgrades keep, so a later provision leaves a password the operator chose alone.
    The form serves only the box account, uid 1000; an operator at another uid keeps the
    staged password, since `!` would leave that account with no password to log in with."""
    marker = vm.base / OPERATOR_RESET
    if marker.exists():
        return
    if str(uid) != '1000':
        print(f'{user} is uid {uid}, not the box account (uid 1000): its staged password stays')
        return
    for option in ('-d', '-l'):
        vm.guest(f'sudo -n /usr/bin/passwd {option} {shlex.quote(user)}', check=True)
    # Recorded before the restart: were that to fail, another reset could undo a password chosen since.
    marker.write_text(f'{user}\n')
    if vm.guest(f'sudo -n /bin/sh -c {shlex.quote(RESTART_LOGIN)}').returncode:
        print(f'{user} chooses a password at the login screen after a reboot: bdm could not be restarted')
    else:
        print(f'{user} now chooses a password at the login screen')


PROOF = 'fn main() { println!("{}", std::env::args().skip(1).collect::<Vec<_>>().join(" ")); }'


def prove_toolchain(vm, name):
    """Compile and run a small program in the VM with an installed toolchain.

    The compiler runs with the machine's own /lib, which a sync of its programs may have made newer
    than the runtime of the toolchain's manifest, so what counts is that it works there."""
    version = f'{TOOLCHAINS}/{name}'
    # The flags are bcargo's.
    script = f'''set -eu
work=$(/bin/mktemp -d "$HOME/.toolchain-proof.XXXXXX")
trap 'cd / && /bin/rm -rf "$work"' EXIT
cd "$work"
printf '%s\\n' {shlex.quote(PROOF)} > proof.rs
export TMPDIR="$work" RUST_TARGET_PATH={version}/targets
{version}/bin/rustc --edition=2021 -Dwarnings --sysroot={version}/sysroot \\
    --target={version}/targets/{toolchain.toolchain_arch(name)}-breenix.json \\
    -Clinker={version}/bin/bld -Clink-arg=-T{version}/lib/linker.ld -Lnative={version}/lib \\
    -Clink-arg=--allow-multiple-definition -Cdefault-linker-libraries=no proof.rs -o proof
./proof compiled here
'''
    result = vm.guest(f'/bin/sh -c {shlex.quote(script)}', capture_output=True, text=True)
    if result.returncode or result.stdout != 'compiled here\n':
        raise ValueError(f'{name} is installed but not selected, because it cannot compile and run a program there '
                         f'(exit {result.returncode}): {(result.stderr or result.stdout).strip()}')


def provision(vm, version):
    """Install a staged toolchain and btest's account, as the devbox READMEs describe."""
    version = Path(version)
    toolchain.verify_version(version)
    site = vm_site.load_site()
    owner = '{0}:{0}'.format(site['OPERATOR_UID'])

    def run(command, **options):
        return vm.guest(command, check=True, **options)

    run(f'sudo -n /bin/mkdir -p -m 0755 {TOOLCHAINS}')
    subprocess.run(['cargo', 'run', '--quiet', '--release', '--locked', '--manifest-path',
                    ROOT / 'tools/bsync/Cargo.toml', '--', '--sudo', '--ssh-config', vm.ssh_config, version,
                    f'{site["OPERATOR_USER"]}@{ALIAS}:{TOOLCHAINS}/{version.name}'], check=True, cwd=ROOT)
    prove_toolchain(vm, version.name)
    # The root image carries a selection, as a paired root does. The system disk may be older than this toolchain.
    selection = toolchain.SELECTION
    select = (f'printf "%s\\n" {version.name} > {selection}.new && /bin/chmod 0644 {selection}.new && '
              f'/bin/mv -f {selection}.new {selection}')
    run(f'sudo -n /bin/sh -c {shlex.quote(select)}')
    # The next upgrade builds its system disk with it.
    (vm.run / 'toolchain-path').write_text(f'{version}\n')
    if vm.guest(f'/bin/test -L {TOOLCHAINS}/CURRENT').returncode != 0:
        run(f'sudo -n /bin/ln -s {selection} {TOOLCHAINS}/CURRENT')
    if vm.guest('/bin/id btest', capture_output=True).returncode != 0:
        run('sudo -n /usr/sbin/useradd -d /var/lib/btest btest')
    state = '/var/lib/btest'
    for command in (f'/bin/mkdir -p -m 0755 {state} {state}/stage',
                    f'/bin/mkdir -p -m 0700 {state}/runs {state}/work {state}/passed',
                    f'/bin/touch {state}/run.lock', f'/bin/chmod 0600 {state}/run.lock',
                    f'/bin/chown {owner} {state}/runs {state}/stage {state}/passed {state}/run.lock',
                    f'/bin/chown btest:btest {state}/work'):
        run('sudo -n ' + command)
    run('/bin/mkdir -p src/breenix bin .cache/btest')
    devvm_share.provision(vm.guest, site)
    reset_operator_once(vm, site['OPERATOR_USER'], site['OPERATOR_UID'])
    print(f'installed and selected {version.name}')


def qemu_bundles():
    """The GL QEMU app and the priority launcher this checkout boots with, each with its place on the target.

    Both are named by their pin or source hash, so a copy the target already has is current. Without the
    launcher the target would compile it, and a Mac without Xcode cannot."""
    found = subprocess.run([ROOT / 'scripts/build-qemu-gl.sh', '--print-path'], capture_output=True, text=True)
    if found.returncode:
        raise ValueError('no GL QEMU is installed here; build it with scripts/build-qemu-gl.sh')
    app = Path(found.stdout.strip()).parents[2]
    launcher = Path(subprocess.run([ROOT / 'scripts/qemu-ui-launch.sh'], check=True, capture_output=True,
                                   text=True).stdout.strip())
    if app.suffix != '.app' or launcher.name != 'qemu-ui-launch':
        raise ValueError('expected the QEMU-GL app and a built qemu-ui-launch (is BREENIX_QEMU_UI=0 set?)')
    return [(app, f'Library/Caches/breenix/qemu-gl/{app.parent.name}/{app.name}'),
            (launcher.parent, f'Library/Caches/breenix/{launcher.parent.name}')]


def tools_archive():
    """The commit, and a command that writes its scripts/ (all a boot reads) as tar naming it for a Mac with no git."""
    commit = subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=ROOT, text=True).strip()
    if subprocess.check_output(['git', 'status', '--porcelain', '--', 'scripts'], cwd=ROOT, text=True):
        raise ValueError('scripts/ has uncommitted changes; send copies the committed scripts')
    return commit, ['git', '-C', ROOT, 'archive', '--format=tar', f'--add-virtual-file=.breenix-commit:{commit}\n',
                    commit, 'scripts']


def send(vm, host=None, home=None):
    """Copy the stopped VM, the scripts that boot it and QEMU to another Mac, then install them there.

    HOST is an ssh destination; HOME is a local directory standing in for the other Mac's home. Everything
    goes to TARGET under that home. The target's home disk is never overwritten: the VM's own is copied
    only when the target has none, and receive keeps the one there.

    Only a VM built for another login goes: never the default VM, and never one built from the default
    site file, since either would carry the operator's login and password hash."""
    if vm.base == default_base():
        raise ValueError('the default VM is your own and is never sent; set BREENIX_DEVVM_DIR to the VM '
                         'built for the other Mac')
    if recorded_site(vm) == vm_site.default_path().resolve():
        raise ValueError(f'{vm.base} was built from your own site file; build it from the other login\'s')
    vm.require_stopped()
    commit, archive = tools_archive()
    bundles = qemu_bundles()
    if host is not None and (not host or host.startswith('-')):
        raise ValueError('invalid host')

    def remote(script, **options):
        # Homebrew's and python.org's Python are off a non-interactive shell's PATH.
        script = 'set -eu; PATH="/opt/homebrew/bin:/usr/local/bin:$PATH"; ' + script
        if host is not None:
            return subprocess.run(['/usr/bin/ssh', '-o', 'BatchMode=yes', '--', host,
                                   '/bin/sh -c ' + shlex.quote(script)], **options)
        return subprocess.run(['/bin/sh', '-c', script], cwd=home, env=dict(os.environ, HOME=str(home)), **options)

    def pipe(producer, script):
        with subprocess.Popen(producer, stdout=subprocess.PIPE) as source:
            received = remote(script, stdin=source.stdout)
            source.stdout.close()
        if source.returncode or received.returncode:
            raise ValueError(f'copy failed: the sender exited {source.returncode}, the target {received.returncode}')

    staging = f'{TARGET}/incoming'
    places = ' '.join(shlex.quote(dest) for _, dest in bundles)
    # /usr/bin/python3 without the command line tools is a stub that asks to install them.
    survey = remote(
        'py=$(command -v python3 || true); '
        'if [ -z "$py" ] || { [ "$py" = /usr/bin/python3 ] && ! xcode-select -p >/dev/null 2>&1; }; then '
        'echo "the target needs Python 3 (python.org or Homebrew)" >&2; exit 3; fi; '
        f'p={TARGET}/aarch64/launcher.pid; '
        'if [ -f "$p" ] && kill -0 "$(cat "$p")" 2>/dev/null; then '
        'echo "the VM there is running or starting; stop it there first" >&2; exit 3; fi; '
        f'mkdir -p {TARGET}; rm -rf {staging}; mkdir -m 700 {staging} {staging}/breenix {staging}/aarch64; '
        f'if [ -e {TARGET}/aarch64/vm/home.img ]; then echo home; '
        f'awk \'$(NF-1) == "/home" && $NF == "rw" {{ print "volume=" $2 }}\' {TARGET}/aarch64/vm/boot-intent; fi; '
        f'for path in {places}; do [ ! -e "$path" ] || echo "$path"; done',
        stdout=subprocess.PIPE, text=True)
    if survey.returncode:
        raise ValueError(f'the target refused the copy (exit {survey.returncode})')
    present = set(survey.stdout.split())
    if 'home' in present:
        # receive checks this too, but only after the disks have crossed: refuse here before any do.
        ours = home_volume(vm.run)
        theirs = [word.partition('=')[2] for word in present if word.startswith('volume=')]
        try:
            matches = len(theirs) == 1 and str(uuid.UUID(theirs[0])) == ours
        except ValueError:
            matches = False
        if not matches:
            raise ValueError("the VM there mounts another home volume than this one's; nothing was copied")
    pipe(archive, f'tar -xf - -C {staging}/breenix')
    excluded = ['vm/boots', 'vm/boot.lock', 'vm/queued', '*.sock']
    if 'home' in present:
        excluded.append('vm/home.img')
    pipe(['tar', '-cf', '-', '-C', vm.base, *(f'--exclude={pattern}' for pattern in excluded),
          'vm', 'known_hosts', 'ssh_config'], f'tar -xf - -C {staging}/aarch64')
    for source, dest in bundles:
        if dest in present:
            continue
        pipe(['tar', '-cf', '-', '-C', source.parent, source.name],
             f'd={shlex.quote(dest)}; mkdir -p "$(dirname "$d")"; rm -rf "$d.part"; mkdir "$d.part"; '
             f'tar -xf - -C "$d.part"; mv "$d.part"/{shlex.quote(source.name)} "$d"; rmdir "$d.part"')
    received = remote(f'cd {TARGET}; BREENIX_DEVVM_DIR="$PWD/aarch64" '
                      'python3 incoming/breenix/scripts/devvm.py receive --from "$PWD/incoming"')
    if received.returncode:
        raise ValueError(f'the target could not install the copy (exit {received.returncode})')
    print(f'sent {commit}; on the target: ~/{TARGET}/breenix/scripts/devvm.sh start')


def staged_connection(scratch):
    """The login and host key that a staged ssh_config and known_hosts name."""
    user, = [line.split()[1] for line in (scratch / 'ssh_config').read_text().splitlines()
             if line.strip().startswith('User ')]
    kind, key = (scratch / 'known_hosts').read_text().split()[1:3]
    return user, f'{kind} {key}'


def receive(vm, incoming):
    """Install what send staged in INCOMING, as upgrade publishes a new system: /home stays.

    INCOMING holds aarch64/ (the run and its pinned connection) and breenix/ (scripts), which
    replaces the breenix/ beside INCOMING."""
    incoming = Path(incoming).resolve()
    scratch = incoming / 'aarch64'
    staging, tools = scratch / 'vm', incoming / 'breenix'
    with vm.changing():
        upgrading = vm.run.exists()
        home = staging / 'home.img'
        if upgrading:
            vm.require_stopped()
            if home.exists():
                raise ValueError('the copy carries a home disk, and this VM keeps its own')
            if home_volume(staging) != home_volume(vm.run):
                raise ValueError("the copy mounts another home volume than this VM's; rebuild it with upgrade, not build")
            os.link(vm.run / 'home.img', home)
        elif not home.exists():
            raise ValueError('a first copy needs its home disk')
        # The connection names its known_hosts by absolute path, so write it for this Mac.
        vm.write_connection(*staged_connection(scratch), scratch)
        blocked = signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGINT, signal.SIGHUP, signal.SIGTERM})
        try:
            publish(vm, scratch, staging, upgrading)
            installed = incoming.parent / 'breenix'
            if installed.exists():
                installed.rename(incoming / 'replaced')
            tools.rename(installed)
        finally:
            signal.pthread_sigmask(signal.SIG_SETMASK, blocked)
    shutil.rmtree(incoming)
    print(f"{'updated; /home kept' if upgrading else 'installed'}: {vm.run}")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest='command', required=True)
    building, provisioning = (commands.add_parser(name) for name in ('build', 'provision'))
    for command in (building, provisioning):
        command.add_argument('--toolchain', type=Path, required=True)
    commands.add_parser('kernel')
    upgrading = commands.add_parser('upgrade')
    upgrading.add_argument('--sha', required=True)
    for command in (building, upgrading):
        command.add_argument('--wonderland', metavar='W')
        command.add_argument('--guskit', metavar='W')
    starting = commands.add_parser('start')
    starting.add_argument('--no-display', action='store_true')
    sharing = starting.add_mutually_exclusive_group()
    # Without either, the usual port if it is free.
    sharing.add_argument('--collab-host', nargs='?', const=COLLAB_PORT, default=argparse.SUPPRESS, type=int, metavar='PORT')
    sharing.add_argument('--no-collab-host', dest='collab_host', action='store_const', const=None, default=argparse.SUPPRESS)
    starting.add_argument('--resolution', metavar='WxH[@SCALE]')
    sending = commands.add_parser('send').add_mutually_exclusive_group(required=True)
    sending.add_argument('--host')
    sending.add_argument('--home', type=Path)
    commands.add_parser('receive').add_argument('--from', dest='incoming', type=Path, required=True)
    commands.add_parser('stop').add_argument('--force', action='store_true')
    commands.add_parser('status')
    commands.add_parser('ssh').add_argument('words', nargs=argparse.REMAINDER)
    args = parser.parse_args()
    vm = DevVm(os.environ.get('BREENIX_DEVVM_DIR') or default_base())
    try:
        if args.command == 'build':
            build(vm, args.toolchain.resolve(), args.wonderland, args.guskit)
        elif args.command == 'provision':
            provision(vm, args.toolchain.resolve())
        elif args.command == 'kernel':
            kernel(vm)
        elif args.command == 'upgrade':
            upgrade(vm, args.sha, args.wonderland, args.guskit)
        elif args.command == 'start':
            asked = 'collab_host' in args
            start(vm, not args.no_display, args.collab_host if asked else COLLAB_PORT, args.resolution, asked)
        elif args.command == 'send':
            send(vm, args.host, args.home and args.home.resolve())
        elif args.command == 'receive':
            receive(vm, args.incoming)
        elif args.command == 'stop':
            stop(vm, args.force)
        elif args.command == 'status':
            return 0 if status(vm) else 1
        else:
            vm.require_built()
            os.execv('/usr/bin/ssh', ['ssh', '-F', str(vm.ssh_config), ALIAS, *args.words])
    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
        sys.exit(f'devvm: {error}')
    return 0


if __name__ == '__main__':
    sys.exit(main())
