"""Read and change the files of an ext2 image, on a Mac too."""
from pathlib import Path
import re
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent / 'metal'))
import metal_root


class Ext2:
    """The tree of an ext2 image, changed with debugfs: nothing is mounted, and no owner is lost."""

    def __init__(self, image):
        self.image = image
        self.debugfs, = metal_root.require_e2fsprogs('debugfs')

    def ask(self, command):
        return subprocess.run([self.debugfs, '-R', command, str(self.image)], check=True, capture_output=True).stdout

    def exists(self, path):
        return b'Inode:' in self.ask('stat ' + path)

    def entries(self, path):
        """The names in a folder, each with whether it is a folder."""
        for line in self.ask('ls -p ' + path).decode(errors='surrogateescape').splitlines():
            fields = line.split('/')
            if len(fields) >= 7 and fields[1] != '0' and fields[5] not in ('.', '..'):
                yield fields[5], fields[2].startswith('04')

    def change(self, commands):
        run = subprocess.run([self.debugfs, '-w', '-f', '-', str(self.image)], check=True, capture_output=True,
                             input=('\n'.join(commands) + '\n').encode(errors='surrogateescape'))
        problems = [line for line in run.stderr.decode(errors='replace').splitlines()
                    if not re.match(r'debugfs [0-9]', line)]
        if problems:
            raise ValueError('debugfs: ' + problems[0])

    def removal(self, path, folder):
        if not folder:
            return ['rm ' + path]
        commands = []
        for name, inner in self.entries(path):
            commands += self.removal(f'{path}/{name}', inner)
        return commands + ['rmdir ' + path]

    def remove(self, path):
        if self.exists(path):
            self.change(self.removal(path, b'Type: directory' in self.ask('stat ' + path)))

    def write(self, path, text, mode):
        with tempfile.NamedTemporaryFile('w', dir=self.image.parent) as source:
            source.write(text)
            source.flush()
            self.change(([f'rm {path}'] if self.exists(path) else []) + [
                f'write {source.name} {path}', f'set_inode_field {path} mode 0{0o100000 | mode:o}',
                f'set_inode_field {path} uid 0', f'set_inode_field {path} gid 0'])
        if self.ask('cat ' + path).decode() != text:
            raise ValueError('the image did not keep ' + path)
