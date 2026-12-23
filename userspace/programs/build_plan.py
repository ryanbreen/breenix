#!/usr/bin/env python3
"""Say which Cargo calls build.sh makes, one a line: a group and the programs it builds.

  build_plan.py            everything the ordinary images install
  build_plan.py NAME...    only these programs, by package or by the name they are installed as

`programs` are binaries of userspace/programs. `artifacts` are the ones built apart with
ui-suite-artifacts. A `userland` line is one call for packages of userland/. Cargo joins the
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
from userland_programs import program_name

# Built with a feature that must not reach libuitest in the ordinary applications.
ARTIFACTS = ('suite-ui-testing', 'suite-gui-apps', 'ui-runner-fixture_test')
HOSTED = ('suite-rust-host',)
# Installed names of a program with another name: links that scripts/install-layout.sh makes,
# and the one program that build.sh renames.
LINKS = {'[': 'bracket', 'sh': 'psh', 'ash': 'psh', 'c++filt': 'cxxfilt', 'mklost+found': 'mklost-found',
         **dict.fromkeys(('linux32', 'linux64', 'uname26', 'i386', 'x86_64'), 'setarch'), 'hello_world': 'hello_std_real'}


def metadata(manifest, *options):
    return json.loads(subprocess.check_output([
        'cargo', 'metadata', '--format-version=1', '--manifest-path', ROOT / manifest, *options], cwd=ROOT))


def installed(userland, layout):
    """The userland packages that the ordinary images install."""
    patterns = [row[1] for line in layout.splitlines() if (row := line.split()) and row[0] == 'bin']
    names = []
    for package in userland['packages']:
        name = program_name(Path(package['manifest_path'])) if package['id'] in userland['workspace_members'] else None
        if name is None:
            continue
        if name not in binaries(package) or not any(fnmatchcase(name, pattern) for pattern in patterns):
            sys.exit(f'No matching binary and layout for userland package {name}')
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


def userland_calls(packages, names):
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
    return [('userland', members) for members, _ in calls]


def plan(names, metadata, programs, layout):
    packages, userland = metadata['packages'], installed(metadata, layout)
    if not names:
        return [('programs', []), *userland_calls(packages, userland), ('artifacts', list(ARTIFACTS))]
    chosen = {'programs': [], 'userland': [], 'artifacts': []}
    for name in dict.fromkeys(names):
        # Cargo package names cannot hold a dot: mkfs.ext2 is a link to mkfs-ext2.
        program = LINKS.get(name, name if name in userland + programs else name.replace('.', '-'))
        if program in HOSTED:
            sys.exit(f'{name} is a hosted program; use --rust-host')
        group = ('artifacts' if program in ARTIFACTS else 'userland' if program in userland else
                 'programs' if program in programs else None)
        if group is None:
            sys.exit(f'No package builds a program named {name}')
        if program not in chosen[group]:
            chosen[group].append(program)
    calls = [(group, chosen[group]) for group in ('programs', 'artifacts') if chosen[group]]
    return calls + userland_calls(packages, chosen['userland'])


def main():
    names = sys.argv[1:]
    # Only a named program needs this list, and it needs no dependencies.
    programs = [name for package in metadata('userspace/programs/Cargo.toml', '--no-deps')['packages']
                for name in binaries(package)] if names else []
    layout = (ROOT / 'libs/libbreenix/src/layout.tsv').read_text()
    for group, members in plan(names, metadata('userland/Cargo.toml', '--locked'), programs, layout):
        print(group, *members)


if __name__ == '__main__':
    main()
