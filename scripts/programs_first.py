"""Whether a machine's programs are new enough for a kernel that is to replace its own.

A kernel can change a system call that programs make. `programs` under package.metadata in kernel/Cargo.toml then names
the Breenix commit whose programs, or later ones, that kernel needs, and the programs go to a machine before the kernel.
So does a Rust toolchain, if the machine has one: the C library in it goes into each program that is built there.
What gives a machine a kernel alone asks here first: `devvm.sh kernel`, `metal-run install-persistent --kernel-only`,
and `cloud/update-kernel`."""
import json
from pathlib import Path
import re
import subprocess
import tomllib

ROOT = Path(__file__).resolve().parents[1]
# bdev's record of a sync that has not ended, that of the last one, and what an image says of itself.
NEXT, RECORD, IMAGE = ('/var/lib/btest/userland-sync.next', '/var/lib/btest/userland-sync.json',
                       '/usr/lib/breenix/userland.json')
SELECTED = '/usr/lib/breenix/rust-current'
# Every machine lets its operator use sudo without a password. Each file's text comes after a line that names it.
READ = (f'cat /proc/mounts && sudo -n true && for file in {NEXT} {RECORD} {IMAGE} '
        f'$(test -f {SELECTED} && echo /opt/breenix/rust/$(cat {SELECTED})/MANIFEST.json)'
        '; do echo "== $file"; if sudo -n test -f $file; then sudo -n cat $file; echo; fi; done')
FIRST = 'the programs go first: bdev sync-userland --commit origin/main'


def local(*words):
    return subprocess.run(['git', '-C', str(ROOT), *words], capture_output=True, text=True)


def commit_of(kernel):
    """The commit that a kernel's bytes name, or None when they do not name exactly one."""
    found = set(re.findall(rb'Breenix version [ -~]{1,80} commit=([0-9a-f]{7,40}(?:-dirty)?)', kernel))
    return found.pop().decode() if len(found) == 1 else None


def needed(kernel=None, git=local):
    """The commit whose programs the kernel of a commit needs, or of this checkout, or None."""
    if kernel is None:
        text = (ROOT / 'kernel/Cargo.toml').read_text()
    else:
        shown = git('show', kernel.removesuffix('-dirty') + ':kernel/Cargo.toml')
        if shown.returncode:
            raise ValueError(f'cannot tell which programs the kernel of {kernel} needs; run git fetch')
        text = shown.stdout
    return tomllib.loads(text)['package'].get('metadata', {}).get('programs')


def reaches(oldest, commit, git=local):
    status = git('merge-base', '--is-ancestor', oldest, commit).returncode
    if status not in (0, 1):
        raise ValueError(f'cannot compare Breenix {oldest} with {commit}; run git fetch')
    return status == 0


def answer(said):
    """The mounts, and each file that is there, of what READ gave."""
    mounts, *files = re.split(r'^== (.*)\n', said.decode(errors='replace'), flags=re.MULTILINE)
    return mounts, {name: text for name, text in zip(files[::2], files[1::2]) if text.strip()}


def of_disk(text):
    """What READ gives, by the disk of a VM that does not run: `text` gives the text of a file, or None."""
    names = [NEXT, RECORD, IMAGE]
    if selected := text(SELECTED):
        names.append(f'/opt/breenix/rust/{selected.strip()}/MANIFEST.json')
    return ''.join(f'== {name}\n{text(name) or ""}\n' for name in names).encode()


def old_toolchain(files, oldest, kernel, git):
    """The ID of the machine's Rust toolchain, if its C library is from before a commit."""
    text = next((text for name, text in files.items() if name.startswith('/opt/breenix/rust/')), None)
    if text is None:
        return None
    manifest = json.loads(text)
    record = f'toolchain/rust-host/e6/{manifest["id"].split("-")[0]}.json'
    since = git('rev-list', '--ignore-missing', kernel, 'origin/main', f'^{oldest}^', '--', record).stdout.split()
    pins = {json.loads(git('show', f'{commit}:{record}').stdout)['files_sha256']['lib/tools/libc.a']
            for commit in {oldest, *since}}
    return None if manifest['files']['lib/libc.a']['sha256'] in pins else manifest['id']


def programs(mounts, files, disk=None):
    """The Breenix commit of a machine's programs, by what it said, or None, and that of each program that a sync of a
    few has brought since. `disk` is the commit of a VM's disk, which holds the record too."""
    root = next((line.split()[0] for line in mounts.splitlines() if line.split()[1:2] == ['/']), None)
    if NEXT in files:
        raise ValueError('a sync of its programs stopped partway: run bdev sync-userland again')
    record = json.loads(files.get(RECORD, '{}'))
    image = record.get('image', {})
    whole, few = disk or json.loads(files.get(IMAGE, '{}')).get('commit'), {}
    # A record of the system that was there before a new image says nothing.
    if image.get('commit') == disk if disk else image.get('root') == root:
        whole = record.get('commit') or whole
        for sync in record.get('syncs', []):
            # The paths among the names are text and fonts.
            few = few | {name: sync['commit'] for name in sync['only'] if name[0] != '/'} if sync['only'] else {}
    return whole, few


def require(read, kernel=None, disk=None, git=local):
    """Raise ValueError if a machine's programs are older than the kernel of a commit needs, or this checkout's.

    `read` runs a command on the machine and returns what it wrote. `git` runs git in a repository that has both
    commits."""
    oldest = needed(kernel, git)
    if oldest is None:
        return
    mounts, files = answer(read(READ))
    has, few = programs(mounts, files, disk)
    new = lambda commit: reaches(oldest, commit.removesuffix('-dirty'), git)
    if has is None or not new(has):
        raise ValueError(f'this kernel needs the programs of Breenix {oldest} or later, and the machine has those of '
                         f'{has or "a commit that it does not name"}; {FIRST}')
    enough = {commit: new(commit) for commit in set(few.values())}
    if old := sorted(name for name, commit in few.items() if not enough[commit]):
        raise ValueError(f'this kernel needs the programs of Breenix {oldest} or later, and a sync of a few brought '
                         f'older ones to the machine: {", ".join(old)}; {FIRST}')
    if old := old_toolchain(files, oldest, (kernel or 'HEAD').removesuffix('-dirty'), git):
        raise ValueError(f"programs that the machine's Rust toolchain {old} builds do not run on this kernel: stage "
                         "this Breenix's toolchain and select it there first (scripts/devbox/README.md)")
