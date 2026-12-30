#!/usr/bin/env python3
"""Say which Cargo calls build.sh makes, one a line: a group and the programs it builds.

  build_plan.py            everything the ordinary images install
  build_plan.py NAME...    only these programs, by package or by the name they are installed as

`programs` are binaries of userspace/programs. `artifacts` are the ones built apart with
ui-suite-artifacts. guskit/app is Gus Kit, from its own checkout. The other groups are workspaces,
userland (Wonderland's commands), userspace/commands (Breenix's own), and userspace/breenfs (the ones
that share the kernel's sources of BreenFS), and build/bcrypt-pbkdf and build/yescrypt-hash, programs with
a repository of their own (bcrypt-pbkdf.toml and yescrypt-hash.toml).
A line is one call for their packages. Cargo joins the
features that one call's packages ask of a shared dependency, so packages that would change
each other's dependencies get separate calls, and each program is the one its own call builds.
"""
from fnmatch import fnmatchcase
import json
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'scripts'))
from lanes import APART, pinned
from userland_programs import program_name

# Built with a feature that must not reach libuitest in the ordinary applications.
ARTIFACTS = ('suite-ui-testing', 'suite-gui-apps', 'ui-runner-fixture_test')
HOSTED = ('suite-rust-host',)
GUSKIT = 'guskit/app'
# Where the packages with one program each are.
WORKSPACES = ('userland', 'userspace/commands')
BREENFS = 'userspace/breenfs'
# Installed names of a program with another name: links that scripts/install-layout.sh makes,
# and the one program that build.sh renames.
LINKS = {'[': 'bracket', 'sh': 'psh', 'ash': 'psh', 'c++filt': 'cxxfilt', 'mklost+found': 'mklost-found',
         **dict.fromkeys(('linux32', 'linux64', 'uname26', 'i386', 'x86_64'), 'setarch'), 'hello_world': 'hello_std_real'}


def metadata(manifest, *options):
    return json.loads(subprocess.check_output([
        'cargo', 'metadata', '--format-version=1', '--manifest-path', ROOT / manifest, *options], cwd=ROOT))


def installed(workspace, layout):
    """The packages of a workspace that the ordinary images install."""
    patterns = [row[1] for line in layout.splitlines() if (row := line.split()) and row[0] == 'bin']
    names = []
    for package in workspace['packages']:
        name = program_name(Path(package['manifest_path'])) if package['id'] in workspace['workspace_members'] else None
        if name is None:
            continue
        if name not in binaries(package) or not any(fnmatchcase(name, pattern) for pattern in patterns):
            sys.exit(f'No matching binary and layout for package {name}')
        names.append(name)
    return names


def binaries(package):
    return [target['name'] for target in package['targets'] if 'bin' in target['kind']]


def features(packages, name):
    """What building `name` alone asks of each package under it.

    A request for one target only counts apart from the same request for every target.
    """
    asked, pending = {}, [name]
    while pending:
        for dependency in packages[pending.pop()]['dependencies']:
            if dependency['kind'] == 'dev':
                continue
            if dependency['name'] not in asked:
                pending.append(dependency['name'])
            wants = asked.setdefault(dependency['name'], set())
            wants.update((feature, dependency['target']) for feature in dependency['features'])
            # A request for default features counts only if the package defines some.
            if dependency['uses_default_features'] and packages[dependency['name']]['features'].get('default'):
                wants.add(('default', dependency['target']))
    return asked


def package_calls(workspace, packages, names):
    """The fewest calls, in order, whose packages agree on every dependency they share."""
    by_name = {package['name']: package for package in packages}
    calls = []
    for name in names:
        asked = features(by_name, name)
        for members, joined in calls:
            if all(joined.get(dependency, wants) == wants for dependency, wants in asked.items()):
                break
        else:
            members, joined = [], {}
            calls.append((members, joined))
        members.append(name)
        joined.update(asked)
    return [(workspace, members) for members, _ in calls]


def plan(names, workspaces, programs, layout, guskit):
    """`workspaces` has each workspace's `cargo metadata` by the group's name. `guskit` are
    the programs of Gus Kit's checkout."""
    # What an image has to hold is read from this plan, so nothing later would miss the program.
    if not names and 'guskit' not in guskit:
        sys.exit(f'{GUSKIT} has no program named guskit, which the images need')
    commands = {name: group for group, metadata in workspaces.items() for name in installed(metadata, layout)}
    chosen = {'programs': [], GUSKIT: [], 'artifacts': [], **{group: [] for group in workspaces}}

    def package_groups():
        return [call for group, metadata in workspaces.items()
                for call in package_calls(group, metadata['packages'], chosen[group])]
    if not names:
        for name, group in commands.items():
            chosen[group].append(name)
        return [('programs', []), (GUSKIT, list(guskit)), *package_groups(), ('artifacts', list(ARTIFACTS))]
    for name in dict.fromkeys(names):
        # Cargo package names cannot hold a dot: mkfs.ext2 is a link to mkfs-ext2.
        program = LINKS.get(name, name if name in commands or name in programs or name in guskit else name.replace('.', '-'))
        if program in HOSTED:
            sys.exit(f'{name} is a hosted program; use --rust-host')
        group = 'artifacts' if program in ARTIFACTS else commands.get(program) or (
            'programs' if program in programs else GUSKIT if program in guskit else None)
        if group is None:
            sys.exit(f'No package builds a program named {name}')
        if program not in chosen[group]:
            chosen[group].append(program)
    return [(group, chosen[group]) for group in ('programs', GUSKIT, 'artifacts') if chosen[group]] + package_groups()


def main():
    names = sys.argv[1:]
    # Only a named program needs this list, and it needs no dependencies.
    programs = [name for package in metadata('userspace/programs/Cargo.toml', '--no-deps')['packages']
                for name in binaries(package)] if names else []
    guskit = [name for package in metadata(f'{GUSKIT}/Cargo.toml', '--no-deps')['packages'] for name in binaries(package)]
    layout = (ROOT / 'libs/libbreenix/src/layout.tsv').read_text()
    groups = (*WORKSPACES, BREENFS)
    for name in APART:
        if not names or name in names:
            pinned(ROOT, name)
            groups += (f'build/{name}',)
    workspaces = {group: metadata(f'{group}/Cargo.toml') for group in groups}
    for group, members in plan(names, workspaces, programs, layout, guskit):
        print(group, *members)


if __name__ == '__main__':
    main()
