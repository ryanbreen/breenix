#!/usr/bin/env python3
"""The persistent ARM64 development VM (docs/dev-vm.md).

The image, launch and stop all come from scripts/vm-persistent.sh. This adds
what a machine someone works on needs and a suite boot must not have: BreenFS
disks that outlive a stop, 4 GiB of memory, a fixed loopback SSH port, a host
key known before the first login and a launcher detached from its shell.

  devvm.sh build --toolchain VERSION   build the disks (VERSION: a staged <out>/<id>)
  devvm.sh start [--no-display]        boot, detached, and wait for SSH
  devvm.sh provision --toolchain VERSION
                                       install the toolchain and btest's account
  devvm.sh status | ssh [COMMAND] | stop [--force]
"""
import argparse
import json
import os
from pathlib import Path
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
from metal_persist import intent  # noqa: E402
import toolchain  # noqa: E402
import vm_site  # noqa: E402

LAUNCHER = ROOT / 'scripts/vm-persistent.sh'
ALIAS = 'arm64-dev'
PORT = 2222
MEMORY_MIB = 4096
SYSTEM_BYTES = 16 << 30
HOME_BYTES = 64 << 30
NICE = 15
READY_SECONDS = 300
TOOLCHAINS = '/opt/breenix/rust'
# init copies the machine's own host key from here into /etc/ssh (ssh/machine_state.rs).
HOST_KEYS = '/.breenix-shared/etc/ssh'


class DevVm:
    def __init__(self, base, port=PORT):
        self.base = Path(base)
        self.port = port
        self.run = self.base / 'vm'
        self.ssh_config = self.base / 'ssh_config'
        self.known_hosts = self.base / 'known_hosts'
        self.launcher_pid = self.base / 'launcher.pid'
        self.qemu_pid = self.base / 'qemu.pid'
        self.log = self.base / 'launch.log'

    def require_built(self):
        if not (self.run / '.breenix-vm-keep').exists():
            raise ValueError(f'no dev VM in {self.base}; run devvm.sh build first')

    def qemu(self):
        """The pid of the QEMU serving this VM, found by its own QMP socket argument."""
        listing = subprocess.run(['ps', '-axww', '-o', 'pid=,command='], check=True,
                                 capture_output=True, text=True).stdout
        for line in listing.splitlines():
            pid, _, command = line.strip().partition(' ')
            if f'unix:{self.run.resolve()}/qmp.sock,' in command:
                return int(pid)
        return None

    def guest(self, command, **options):
        return subprocess.run(['/usr/bin/ssh', '-F', self.ssh_config, '-T', '-o', 'BatchMode=yes', ALIAS, command],
                              stdin=subprocess.DEVNULL, **options)

    def write_connection(self, user, public_key):
        kind, key = public_key.split()[:2]
        self.known_hosts.write_text(f'{ALIAS} {kind} {key}\n')
        self.ssh_config.write_text(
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


def boot_intent(volumes):
    """Both BreenFS volumes by UUID, read-write. The kernel takes a BreenFS /home from an intent only.

    It lets the persistent target write /home and refuses that to any other; the boot mode stays desktop.
    """
    return intent('persistent', mounts=[(volumes['breenfs-system'], '/', True), (volumes['breenfs-home'], '/home', True)],
                  mount_guids=volumes)


def build(vm, version):
    if vm.run.exists():
        raise ValueError(f'{vm.run} holds the dev VM already; its disks are not rebuilt in place')
    site = vm_site.load_site()
    vm.base.mkdir(mode=0o700, parents=True, exist_ok=True)
    staging = vm.base / 'building'
    os.setpriority(os.PRIO_PROCESS, 0, NICE)
    environment = {name: value for name, value in os.environ.items()
                   if name not in ('CARGO_TARGET_DIR', 'CARGO_BUILD_TARGET_DIR', 'BREENFS_TOOLS_DIR')}
    # Homebrew keeps e2fsprogs off PATH, and the image builders look it up there.
    e2fsprogs, = toolchain.require_e2fsprogs('debugfs')
    environment['PATH'] += f':{Path(e2fsprogs).parent}'
    # Unwind on a hangup or a kill too, so no account file or host key is left behind.
    for signum in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(signum, lambda number, _: sys.exit(128 + number))
    toolchain.verify_version(version)
    with tempfile.TemporaryDirectory(prefix='account-', dir=vm.base) as private:
        account = Path(private) / 'account'
        subprocess.run([sys.executable, ROOT / 'scripts/vm_site.py', 'operator-account', '--out', account], check=True)
        subprocess.run([LAUNCHER, 'qemu', 'build', '--run-dir', staging, '--operator-account', account],
                       check=True, env=environment)
    try:
        finish_build(staging, version, vm, site, environment)
        staging.rename(vm.run)
    except BaseException:
        shutil.rmtree(staging)
        raise
    hosts = Path.home() / '.config/breenix-devbox' / f'{ALIAS}.json'
    home = f'/home/{site["OPERATOR_USER"]}'
    hosts.parent.mkdir(parents=True, exist_ok=True)
    if not hosts.exists():
        hosts.write_text(json.dumps({
            'host': ALIAS, 'ssh_config': str(vm.ssh_config), 'source': f'{home}/src/breenix',
            'cache': f'{home}/.cache/btest', 'btest_path': f'{home}/bin/btest'}, indent=2) + '\n')
    print(f'built {vm.run}; bdev reads {hosts}')


def finish_build(run, version, vm, site, environment):
    """Turn a sealed source build into the dev VM's own disks."""
    commit = json.loads((run / 'build.json').read_text())['commit']
    system, home = run / 'system.img', run / 'home.img'
    toolchain.release(version, system, 'aarch64')
    public_key = stage_host_key(system)
    # The BreenFS volume takes the length of the image it is made from.
    with system.open('r+b') as image:
        image.truncate(SYSTEM_BYTES)
    volumes = {'breenfs-system': str(uuid.uuid4()), 'breenfs-home': str(uuid.uuid4())}
    bare = {role: name.replace('-', '') for role, name in volumes.items()}
    converted = run / 'system.breenfs'
    subprocess.run([ROOT / 'scripts/create-breenfs-root.sh', system, converted, bare['breenfs-system']],
                   check=True, env=environment)
    converted.replace(system)
    home.unlink()
    subprocess.run([ROOT / 'tools/breenfs/target/release/breenfs-mkfs', '--uuid', bare['breenfs-home'],
                    '--size', str(HOME_BYTES), home], check=True)
    (run / 'boot-intent').write_bytes(boot_intent(volumes))
    for name in ('breenfs-system.img', 'breenfs-home.img', 'test-root.img', 'volume-guids.json'):
        (run / name).unlink()
    for disk in (system, home):
        disk.chmod(0o600)
    # The disks no longer match the source build, so seal them as an imported
    # run: not evidence, and free to change between boots.
    subprocess.run([sys.executable, ROOT / 'scripts/vm-artifacts.py', 'seal', ROOT, run, ''], check=True)
    (run / 'source-commit').write_text(commit + '\n')
    # Checkouts older than this marker refuse the run instead of deleting it.
    (run / '.breenix-vm-persistent').unlink()
    (run / '.breenix-vm-keep').touch()
    vm.write_connection(site['OPERATOR_USER'], public_key)


def ssh_answers(port):
    try:
        with socket.create_connection(('127.0.0.1', port), timeout=2) as connection:
            return connection.recv(4) == b'SSH-'
    except OSError:
        return False


def start(vm, display=True):
    vm.require_built()
    if vm.qemu() is not None:
        raise ValueError('the dev VM is already running')
    command = [LAUNCHER, 'qemu', 'boot', '--run-dir', vm.run.resolve(), '--mode', 'desktop',
               '--memory-mib', str(MEMORY_MIB), '--ssh-port', str(vm.port)]
    if not display:
        command.append('--no-display')
    with vm.log.open('wb') as log:
        # Its own session, so it outlives the terminal that started it.
        launcher = subprocess.Popen(command, cwd=ROOT, stdin=subprocess.DEVNULL, stdout=log,
                                    stderr=subprocess.STDOUT, start_new_session=True)
    vm.launcher_pid.write_text(f'{launcher.pid}\n')
    deadline = time.monotonic() + READY_SECONDS
    while not ssh_answers(vm.port):
        if launcher.poll() is not None:
            raise ValueError(f'the launcher exited with {launcher.returncode}; see {vm.log}')
        if time.monotonic() > deadline:
            waiting = 'the guest has not answered' if vm.qemu() else 'the Mac boot slot is busy; the VM is queued'
            raise ValueError(f'{waiting} after {READY_SECONDS} s; see {vm.log}')
        time.sleep(0.5)
    pid = vm.qemu()
    # The display launcher resets the niceness it inherits, so set it on QEMU itself.
    os.setpriority(os.PRIO_PROCESS, pid, NICE)
    vm.qemu_pid.write_text(f'{pid}\n')
    status(vm)


def stop(vm, force=False):
    vm.require_built()
    if vm.qemu() is None:
        raise ValueError('the dev VM is not running')
    # Quitting QEMU is a power cut to the guest: write its files back first.
    if not force and vm.guest('/usr/bin/sync').returncode != 0:
        raise ValueError('the guest could not sync its disks, so it was left running; '
                         'stop --force quits without the sync')
    subprocess.run([LAUNCHER, 'qemu', 'stop', '--run-dir', vm.run, '--keep'], check=True)
    for path in (vm.launcher_pid, vm.qemu_pid):
        path.unlink(missing_ok=True)
    print('stopped; the disks are kept')


def status(vm):
    vm.require_built()
    pid = vm.qemu()
    if pid is None:
        print(f'stopped; start it with scripts/devvm.sh start ({vm.run})')
        return False
    print(f'running: QEMU pid {pid}, nice {os.getpriority(os.PRIO_PROCESS, pid)}, 127.0.0.1:{vm.port} -> guest 22')
    print(vm.ssh_command())
    return True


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
    installed = run('/bin/sha256sum /lib/ld-breenix.so /lib/libc.so', capture_output=True, text=True).stdout
    selected = toolchain.current_line(version.parent, version.name, installed.splitlines())
    # The root image carries the selection, as a paired root does.
    if run('/bin/cat /usr/lib/breenix/rust-current', capture_output=True, text=True).stdout != f'{selected}\n':
        raise ValueError(f'the system disk selects another toolchain than {selected}; build it with this one')
    if vm.guest(f'/bin/test -L {TOOLCHAINS}/CURRENT').returncode != 0:
        run(f'sudo -n /bin/ln -s /usr/lib/breenix/rust-current {TOOLCHAINS}/CURRENT')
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
    print(f'installed {selected}')


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest='command', required=True)
    for name in ('build', 'provision'):
        commands.add_parser(name).add_argument('--toolchain', type=Path, required=True)
    commands.add_parser('start').add_argument('--no-display', action='store_true')
    commands.add_parser('stop').add_argument('--force', action='store_true')
    commands.add_parser('status')
    commands.add_parser('ssh').add_argument('words', nargs=argparse.REMAINDER)
    args = parser.parse_args()
    vm = DevVm(os.environ.get('BREENIX_DEVVM_DIR') or Path.home() / 'Library/Caches/breenix-devvm/aarch64')
    try:
        if args.command in ('build', 'provision'):
            globals()[args.command](vm, args.toolchain.resolve())
        elif args.command == 'start':
            start(vm, not args.no_display)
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
