#!/usr/bin/env python3
"""The disk that our tests start: the ordinary ext2 image, and what only tests need.

No image has the files, suites, and accounts that scripts/cloud/left_out.py lists for our tests. A script that boots
a test takes its disk from here:

  test_image.py aarch64|x86_64   make target/ext2-aarch64-tests.img or target/ext2-tests.img if something that it is
                                 made of is newer, and write its path
  test_image.py --add IMAGE --arch aarch64|x86_64 [--programs DIR]
                                 put them into IMAGE

It needs e2fsprogs, and ssh-keygen for the test key, which is new in each image unless BREENIX_TEST_SSH_KEY_DIR names
the folder of one.
"""
import argparse
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(ROOT / 'scripts'), str(ROOT / 'scripts/cloud')]
from ext2_image import Ext2
import left_out

# target/ext2.img is what an x86-64 boot writes to.
SEEDS = {'aarch64': 'target/ext2-aarch64.img', 'x86_64': 'testdata/ext2.img'}
PROGRAMS = {'aarch64': 'userspace/programs/aarch64', 'x86_64': 'userspace/programs'}
# These come into a disk by a staging script of their own.
STAGED = {'suite-transfer-fixture', 'suite-toolchain', 'suite-rust-host', 'suite-cxx-runtime'}
KEYS, HOMES = left_out.SECRETS[:2]
WHEEL, GROUP = 'uw', 'ug:x:2100:ua'


def suites(programs):
    return [path for path in sorted(programs.glob('suite-*.elf')) if path.stem not in STAGED]


def make_key(folder):
    folder = Path(os.environ.get('BREENIX_TEST_SSH_KEY_DIR') or folder)
    key = folder / 'id_ed25519'
    if not key.exists():
        subprocess.run(['ssh-keygen', '-q', '-t', 'ed25519', '-N', '', '-C', 'breenix-test-image', '-f', str(key)], check=True)
    return key.read_bytes(), key.with_suffix('.pub').read_bytes()


class Layer:
    """debugfs commands, which run together, and the files that they read."""

    def __init__(self, root, folder):
        self.root, self.folder = root, folder
        self.commands, self.sources = [], 0

    def owned(self, path, mode, owner):
        self.commands += [f'set_inode_field {path} mode 0{mode:o}', f'set_inode_field {path} uid {owner}',
                          f'set_inode_field {path} gid {owner}']

    def directory(self, path, mode=0o755, owner=0):
        if not self.root.exists(path):
            self.commands.append('mkdir ' + path)
        self.owned(path, 0o40000 | mode, owner)

    def install(self, source, path, mode):
        if self.root.exists(path):
            self.commands.append('rm ' + path)
        self.commands.append(f'write {source} {path}')
        self.owned(path, 0o100000 | mode, 0)

    def file(self, path, data, mode=0o644, owner=0):
        source = self.folder / f'file-{self.sources}'
        self.sources += 1
        source.write_bytes(data)
        self.install(source, path, mode)
        self.owned(path, 0o100000 | mode, owner)


def files(layer, block):
    wanted = left_out.ROOT_FILES | left_out.folder_files(block)
    folders = {str(folder) for path in wanted for folder in Path(path).parents
               if str(folder).startswith(left_out.TEST_FOLDERS)}
    for folder in sorted(folders):
        layer.directory(folder)
    linked = [path for path in wanted if '/dir-blocks/' in path]
    for path, data in wanted.items():
        if path not in linked[1:]:
            layer.file(path, data)
    # debugfs gives a directory no block of its own accord for a link.
    layer.commands += [f'expand_dir {Path(linked[0]).parent}'] * (len(linked) // (block // 208) + 1)
    layer.commands += [f'ln {linked[0]} {path}' for path in linked[1:]]
    layer.commands.append(f'set_inode_field {linked[0]} links_count {len(linked)}')


def accounts(layer, key, public):
    """The accounts, whose homes stand beside the test key, because /home is a disk of its own. The key opens sshtest,
    and root lists it, so that a test sees sshd refuse root."""
    names = [record.split(':')[0] for record in left_out.ACCOUNTS]
    numbers = {record.split(':')[0]: record.split(':')[2] for record in left_out.ACCOUNTS}
    added = {'passwd': list(left_out.ACCOUNTS),
             'group': [f'{name}:x:{numbers[name]}:' for name in names] + [GROUP],
             'shadow': [name + ':!:::::::' for name in names]}
    marker = []
    for file, records in added.items():
        lines = layer.root.ask('cat /etc/' + file).decode().splitlines()
        taken = {line.split(':')[0] for line in lines} & {record.split(':')[0] for record in records}
        if taken or not lines:
            raise ValueError(f'/etc/{file} of the image is empty, or it has {" and ".join(sorted(taken))} already')
        if file == 'group':
            if 'wheel:x:10:' not in lines:
                raise ValueError('the image has no group wheel without members')
            lines[lines.index('wheel:x:10:')] += WHEEL
        layer.file('/etc/' + file, '\n'.join(lines + records + ['']).encode(), 0o600 if file == 'shadow' else 0o644)
        marker += [f'{file} {record}' for record in records]
    # persistent-install and the login screen know the tests' accounts by these records, not by their names.
    layer.file(left_out.FIXTURES, '\n'.join([*marker, f'member wheel {WHEEL}', '']).encode())
    layer.directory(HOMES)
    for name in names[1:]:
        layer.directory(f'{HOMES}/{name}', 0o700, numbers[name])
    layer.directory(KEYS)
    layer.file(KEYS + '/id_ed25519', key, 0o600)
    for home, owner in ((KEYS + '/home', numbers['sshtest']), ('/root', 0)):
        layer.directory(home, 0o700, owner)
        layer.directory(home + '/.ssh', 0o700, owner)
        layer.file(home + '/.ssh/authorized_keys', public, 0o600, owner)


def add(image, programs, with_accounts=True):
    root = Ext2(image)
    with tempfile.TemporaryDirectory(prefix='breenix-tests-') as folder:
        layer = Layer(root, Path(folder))
        with Path(image).open('rb') as volume:
            volume.seek(1024 + 24)
            files(layer, 1024 << int.from_bytes(volume.read(4), 'little'))
        for suite in suites(programs):
            layer.install(suite, '/sbin/' + suite.stem, 0o755)
            if not root.exists('/usr/sbin/' + suite.stem):
                layer.commands.append(f'symlink /usr/sbin/{suite.stem} ../../sbin/{suite.stem}')
        if with_accounts:
            accounts(layer, *make_key(Path(folder)))
        root.change(layer.commands)


def make(arch):
    seed = ROOT / SEEDS[arch]
    if not seed.is_file():
        raise ValueError(f'{seed} is missing: scripts/create_ext2_disk.sh --arch {arch} makes it')
    tests = ROOT / 'target' / (seed.stem + '-tests.img')
    programs = ROOT / PROGRAMS[arch]
    inputs = [seed, Path(__file__), Path(left_out.__file__), *suites(programs)]
    if not tests.is_file() or any(path.stat().st_mtime >= tests.stat().st_mtime for path in inputs):
        partial = tests.with_name(f'.{tests.name}.{os.getpid()}')
        try:
            # A Mac clones the file. Neither way copies the holes.
            clone = ['cp', '-c'] if sys.platform == 'darwin' else ['cp', '--sparse=always']
            if subprocess.run([*clone, str(seed), str(partial)], capture_output=True).returncode:
                shutil.copyfile(seed, partial)
            add(partial, programs)
            os.utime(partial)
            partial.replace(tests)
        finally:
            partial.unlink(missing_ok=True)
    return tests


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('made', nargs='?', choices=SEEDS, metavar='ARCH')
    parser.add_argument('--add', type=Path, metavar='IMAGE')
    parser.add_argument('--arch', choices=SEEDS)
    parser.add_argument('--programs', type=Path)
    options = parser.parse_args()
    if (options.made is None) == (options.add is None) or (options.add is None) != (options.arch is None):
        parser.error('give an architecture, or --add with --arch')
    try:
        if options.made:
            print(make(options.made))
        else:
            add(options.add, options.programs or ROOT / PROGRAMS[options.arch])
    except (ValueError, OSError, subprocess.CalledProcessError) as problem:
        sys.exit(f'test_image: {problem}')


if __name__ == '__main__':
    main()
