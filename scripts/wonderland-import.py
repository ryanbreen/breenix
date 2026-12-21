#!/usr/bin/env python3
"""Import Breenix Wonderland into Breenix's tree at a pinned commit, and guard the copy.

    scripts/wonderland-import.py --commit W --repo CLONE   import commit W of a local clone
    scripts/wonderland-import.py --from WORKTREE           import a Wonderland worktree,
                                                           uncommitted edits included
    scripts/wonderland-import.py --check [--repo CLONE]    the guard
    scripts/wonderland-import.py --split                   print Wonderland's userland/Cargo.toml
    scripts/wonderland-import.py --owned-paths             print Breenix's paths under the roots

Breenix keeps a copy of Wonderland at the same paths. scripts/wonderland.tsv names the
import roots, the paths Breenix owns under them, and the two files the import generates.
Every other path under a root is Wonderland's.

An import reads Wonderland from a local clone (fetch it first; the import never reaches
the network) or from a worktree. It replaces every imported path with Wonderland's bytes
and mode, and deletes the imported paths Wonderland lacks. It writes userland/Cargo.toml
from Wonderland's manifest and Breenix's overlay, userland/Cargo.breenix.toml: the
overlay's members join Wonderland's in sorted order, and the overlay's tables follow
Wonderland's. It then runs `cargo generate-lockfile --offline` and writes the pin,
userland/WONDERLAND:

    commit <Wonderland commit>
    digest <SHA-256 over the sorted "mode object path" lines of the imported files and
            of Wonderland's userland/Cargo.toml>
    repository <URL>

A --from import of a worktree with uncommitted edits adds a `worktree` line. It is for
guest proofs only, and the guard refuses it.

The import refuses, and writes nothing, when Wonderland contains a path Breenix owns,
lacks an import root, or adds a program with no placement in
libs/libbreenix/src/layout.tsv. A program is placed by a `bin` row other than the bare
`*` default, or by a `links` row that names it; the same PR adds the rows. It also
refuses, before any write, when any destination (an imported or removed path, the
manifest, the lock, or the pin) is not a plain path under a root, passes through a
symlinked directory, or, for the three files it writes itself, is a symlink: it never
writes or removes through a symlink.

The guard reads the committed tree, HEAD (git ls-tree and git cat-file), not the
working tree. It checks that userland/Cargo.toml is Wonderland's part followed by the
overlay, that the overlay's members are the owned packages, and that Cargo.lock is
current (`cargo metadata --locked`). Once HEAD has userland/WONDERLAND, it also
recomputes the digest from HEAD's imported files and Wonderland's part of HEAD's
manifest, so a commit that edits an imported path or Wonderland's manifest fails;
those change only through a Wonderland commit and a new pin. It then also refuses a
working tree that differs from HEAD under the roots, so cargo reads HEAD's files: it
reads every file there itself and compares its bytes and mode with HEAD's blob and mode,
so no index flag (skip-worktree, assume-unchanged) or core.fileMode=false hides one. With
--repo it also checks that the pinned commit's files and manifest are HEAD's.
"""

from __future__ import annotations

import argparse
import dataclasses
import fnmatch
import hashlib
import os
import re
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from userland_programs import program_name  # noqa: E402

RULES = "scripts/wonderland.tsv"
MANIFEST = b"userland/Cargo.toml"
LOCK = b"userland/Cargo.lock"
OVERLAY = b"userland/Cargo.breenix.toml"
PIN = b"userland/WONDERLAND"
LAYOUT = "libs/libbreenix/src/layout.tsv"
MEMBER = re.compile(r"[A-Za-z0-9_][A-Za-z0-9_./+-]*")
SYMLINK, EXECUTABLE, REGULAR, GITLINK = "120000", "100755", "100644", "160000"
ENV = {**os.environ, "GIT_NO_LAZY_FETCH": "1", "CARGO_NET_OFFLINE": "true",
       "RUSTUP_AUTO_INSTALL": "0"}


class Refused(Exception):
    pass


def show(path):
    return os.fsdecode(path).encode("utf-8", "backslashreplace").decode("utf-8")


def git(repo, *args, data=None):
    result = subprocess.run(["git", "-C", os.fspath(repo), *args], input=data, env=ENV,
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if result.returncode != 0:
        command = " ".join(["git", *map(str, args)])
        raise Refused(f"{command}: {result.stderr.decode(errors='backslashreplace').strip()}")
    return result.stdout


# ----- rules -----

@dataclasses.dataclass
class Rules:
    repository: str
    roots: list[bytes]
    owned: list[bytes]
    generated: list[bytes]

    def root_of(self, path):
        return next((root for root in self.roots if path.startswith(root)), None)

    def is_owned(self, path):
        return any(path == entry.rstrip(b"/") or (entry.endswith(b"/") and path.startswith(entry))
                   for entry in self.owned)

    def aliases_breenix(self, path):
        """Whether a Wonderland path would land on a Breenix-owned or generated path on a
        case-insensitive file system, or on an owned directory's own name."""
        folded = os.fsdecode(path).casefold()
        for entry in self.owned:
            name = os.fsdecode(entry.rstrip(b"/")).casefold()
            if folded == name or (entry.endswith(b"/") and folded.startswith(name + "/")):
                return True
        return any(path != entry and folded == os.fsdecode(entry).casefold()
                   for entry in self.generated)

    def imported(self, path):
        return (self.root_of(path) is not None and not self.is_owned(path)
                and path not in self.generated)

    def pinned(self, path):
        """Whether the pin's digest covers path: every imported file, and Wonderland's
        userland/Cargo.toml (in Breenix, its part of the generated manifest)."""
        return path == MANIFEST or self.imported(path)

    def unsafe_destination(self, path):
        """Why the import may not write or remove path, or None: it must be a plain
        relative path under an import root, with no ".", "..", or ".git" part."""
        parts = path.split(b"/")
        if any(part in (b"", b".", b"..") or part.lower() == b".git" for part in parts):
            return f"{show(path)} is not a plain path in the tree"
        if self.root_of(path) is None:
            return f"{show(path)} is not under an import root"
        return None

    def pathspecs(self):
        return [root.rstrip(b"/") for root in self.roots]

    def owned_packages(self, has_file):
        """Owned package directories directly under userland/, as member names.
        has_file(path) says whether the tree being read has that file."""
        names = []
        for entry in self.owned:
            name = entry[len(b"userland/"):-1]
            if (entry.startswith(b"userland/") and entry.endswith(b"/") and b"/" not in name
                    and has_file(entry + b"Cargo.toml")):
                names.append(os.fsdecode(name))
        return names


def load_rules(breenix):
    path = Path(breenix) / RULES
    repository, roots, owned, generated = [], [], [], []
    for number, line in enumerate(path.read_bytes().split(b"\n"), 1):
        if not line or line.startswith(b"#"):
            continue
        fields = line.split(b"\t")
        if len(fields) != 3 or not fields[1]:
            raise Refused(f"{RULES}:{number}: expected a kind, a path, and a note, separated by tabs")
        kind, value = fields[0].decode(errors="replace"), fields[1]
        if kind == "repository":
            repository.append(value.decode())
            continue
        if value.startswith(b"/") or b"//" in value or any(
                part in (b".", b"..") for part in value.rstrip(b"/").split(b"/")):
            raise Refused(f"{RULES}:{number}: {show(value)} is not a relative path in the tree")
        if kind == "root":
            if not value.endswith(b"/"):
                raise Refused(f"{RULES}:{number}: a root is a directory and ends in /")
            roots.append(value)
        elif kind == "owned":
            owned.append(value)
        elif kind == "generated":
            generated.append(value)
        else:
            raise Refused(f"{RULES}:{number}: unknown kind {kind}")
    rules = Rules(repository[0] if len(repository) == 1 else "", roots, owned, generated)
    if len(repository) != 1:
        raise Refused(f"{RULES}: expected one repository row, found {len(repository)}")
    for entry in owned + generated:
        if rules.root_of(entry) is None:
            raise Refused(f"{RULES}: {show(entry)} is not under an import root")
    for entry in owned:
        if any(other != entry and other.endswith(b"/") and entry.startswith(other) for other in owned):
            raise Refused(f"{RULES}: {show(entry)} is inside another owned directory")
    for name, kind, rows in ((MANIFEST, "generated", generated), (LOCK, "generated", generated),
                             (OVERLAY, "owned", owned), (PIN, "owned", owned)):
        if name not in rows:
            raise Refused(f"{RULES}: {show(name)} must be a {kind} row")
    if len(set(roots + owned + generated)) != len(roots + owned + generated):
        raise Refused(f"{RULES}: a path appears twice")
    return rules


# ----- listings: path -> (mode, object id) -----

def object_id(data, algorithm):
    return hashlib.new(algorithm, b"blob %d\0" % len(data) + data).hexdigest()


def object_format(repo):
    return git(repo, "rev-parse", "--show-object-format").decode().strip()


def commit_listing(repo, commit, rules):
    """Wonderland's files under the roots at commit, from the clone's objects."""
    listing = {}
    out = git(repo, "ls-tree", "-r", "-z", "--full-tree", commit, "--", *rules.pathspecs())
    for record in out.split(b"\0"):
        if not record:
            continue
        meta, path = record.split(b"\t", 1)
        mode, kind, oid = meta.decode().split(" ")
        if mode == GITLINK or kind != "blob":
            raise Refused(f"{show(path)} at {commit} is a submodule, which the import cannot copy")
        listing[path] = (mode, oid)
    return listing


def worktree_paths(repo, rules):
    """Paths under the roots in a worktree's index or its files, except ignored untracked
    ones. git lists the paths; it is never asked whether a file changed."""
    out = git(repo, "ls-files", "-z", "-c", "-o", "--exclude-standard", "--", *rules.pathspecs())
    return set(filter(None, out.split(b"\0")))


def read_entry(full):
    """(mode, bytes) of the file or symlink at full, or None when there is none."""
    try:
        status = os.lstat(full)
    except (FileNotFoundError, NotADirectoryError):
        return None  # an index entry whose file, or a parent directory, is gone
    if os.path.islink(full):
        return SYMLINK, os.readlink(full)
    if not os.path.isfile(full):
        return None
    with open(full, "rb") as file:
        return EXECUTABLE if status.st_mode & 0o100 else REGULAR, file.read()


def worktree_listing(repo, rules):
    """Files under the roots in a worktree, tracked or not, except ignored ones."""
    algorithm = object_format(repo)
    listing, contents = {}, {}
    for path in sorted(worktree_paths(repo, rules)):
        entry = read_entry(os.path.join(os.fsencode(repo), path))
        if entry is not None:
            listing[path] = (entry[0], object_id(entry[1], algorithm))
            contents[path] = entry[1]
    return listing, contents


def read_blobs(repo, oids):
    """Read many blobs through one `git cat-file --batch`."""
    oids = sorted(set(oids))
    out = git(repo, "cat-file", "--batch", data=b"".join(oid.encode() + b"\n" for oid in oids))
    blobs, offset = {}, 0
    for oid in oids:
        end = out.index(b"\n", offset)
        header = out[offset:end].decode().split(" ")
        if len(header) != 3 or header[1] != "blob":
            raise Refused(f"object {oid} is missing from the clone; fetch it first")
        size = int(header[2])
        blobs[header[0]] = out[end + 1:end + 1 + size]
        offset = end + 1 + size + 1
    return blobs


def digest(listing, rules):
    """SHA-256 over the sorted "mode object path" lines of the pinned paths: the imported
    files and Wonderland's userland/Cargo.toml."""
    lines = sorted((path, mode, oid) for path, (mode, oid) in listing.items() if rules.pinned(path))
    hasher = hashlib.sha256()
    for path, mode, oid in lines:
        hasher.update(f"{mode} {oid} ".encode() + path + b"\n")
    return hasher.hexdigest()


def as_wonderland(listing, wonderland, algorithm):
    """A Breenix listing with its generated manifest replaced by Wonderland's part of it,
    as the regular file Wonderland commits, so it compares with Wonderland's listing."""
    return {**listing, MANIFEST: (REGULAR, object_id(wonderland.encode(), algorithm))}


def differences(want, got, rules, limit=10):
    paths = sorted(path for path in want.keys() | got.keys()
                   if rules.pinned(path) and want.get(path) != got.get(path))
    return [show(path) for path in paths[:limit]], len(paths)


# ----- the manifest -----

def render_members(members):
    return "members = [" + ", ".join(f'"{name}"' for name in members) + "]"


def members_line(text, where):
    """Return (lines, index, members) of the one members line of [workspace]."""
    lines = text.splitlines(keepends=True)
    table, found = None, []
    for index, line in enumerate(lines):
        stripped = line.strip()
        if stripped.startswith("["):
            table = stripped.strip("[]").strip()
        elif table == "workspace" and re.match(r"members\s*=", stripped):
            found.append(index)
    if len(found) != 1:
        raise Refused(f"{where}: expected one members line in [workspace], found {len(found)}")
    index = found[0]
    try:
        members = tomllib.loads(lines[index])["members"]
    except tomllib.TOMLDecodeError:
        raise Refused(f"{where}: write the workspace members on one line") from None
    bad = [name for name in members if not isinstance(name, str) or not MEMBER.fullmatch(name)]
    if bad:
        raise Refused(f"{where}: unexpected member names {bad}")
    if lines[index].rstrip("\r\n") != render_members(members):
        raise Refused(f"{where}: write the members line as {render_members(members[:2])[:-1]}, ...]")
    if members != sorted(set(members)):
        raise Refused(f"{where}: the workspace members must be sorted and unique")
    return lines, index, members


def parse_overlay(text):
    """Return (owned members, tables text) of userland/Cargo.breenix.toml."""
    where = show(OVERLAY)
    try:
        data = tomllib.loads(text)
    except tomllib.TOMLDecodeError as error:
        raise Refused(f"{where}: {error}") from None
    if set(data.get("workspace", {})) != {"members"}:
        raise Refused(f"{where}: its [workspace] table holds the members and nothing else")
    lines, index, members = members_line(text, where)
    if index == 0 or lines[index - 1].strip() != "[workspace]":
        raise Refused(f"{where}: the members line follows [workspace] directly")
    tables = "".join(lines[index + 1:]).lstrip("\r\n")
    first = next((line.strip() for line in tables.splitlines()
                  if line.strip() and not line.strip().startswith("#")), "[")
    if not first.startswith("["):
        raise Refused(f"{where}: after the members, the overlay holds only tables")
    return members, tables


def compose(wonderland, overlay):
    """Breenix's userland/Cargo.toml from Wonderland's manifest and the overlay."""
    owned, tables = parse_overlay(overlay)
    lines, index, members = members_line(wonderland, "Wonderland's userland/Cargo.toml")
    clash = sorted(set(owned) & set(members))
    if clash:
        raise Refused(f"Wonderland's userland/Cargo.toml lists Breenix's packages {clash}")
    lines[index] = render_members(sorted(members + owned)) + lines[index][len(lines[index].rstrip("\r\n")):]
    text = "".join(lines) + "\n" + tables
    try:
        tomllib.loads(text)
    except tomllib.TOMLDecodeError as error:
        raise Refused(f"Wonderland's manifest and Breenix's overlay do not combine: {error}") from None
    return text


def split(manifest, overlay):
    """Wonderland's part of Breenix's userland/Cargo.toml: the inverse of compose."""
    owned, tables = parse_overlay(overlay)
    suffix = "\n" + tables
    if not manifest.endswith(suffix):
        raise Refused(f"{show(MANIFEST)} must end with a blank line and the tables of "
                      f"{show(OVERLAY)}, exactly. Keep Wonderland's tables above the overlay, "
                      f"and change Breenix's in both files")
    head = manifest[:len(manifest) - len(suffix)]
    lines, index, members = members_line(head, show(MANIFEST))
    missing = sorted(set(owned) - set(members))
    if missing:
        raise Refused(f"{show(MANIFEST)} lacks the overlay's members {missing}")
    lines[index] = (render_members([name for name in members if name not in owned])
                    + lines[index][len(lines[index].rstrip("\r\n")):])
    wonderland = "".join(lines)
    if compose(wonderland, overlay) != manifest:
        raise Refused(f"{show(MANIFEST)} is not Wonderland's part followed by the overlay")
    return wonderland


def read_text(path, where):
    try:
        return Path(path).read_bytes().decode("utf-8")
    except FileNotFoundError:
        raise Refused(f"{where} is missing") from None
    except UnicodeDecodeError:
        raise Refused(f"{where} is not UTF-8, which TOML requires") from None


# ----- programs and their placement -----

def placements(breenix):
    patterns, linked = [], set()
    for line in (Path(breenix) / LAYOUT).read_text().splitlines():
        fields = line.split()
        if len(fields) >= 2 and fields[0] == "bin" and fields[1] != "*":
            patterns.append(fields[1])
        elif len(fields) >= 3 and fields[0] == "links":
            linked.update(fields[2:])
    return patterns, linked


def programs(root, members):
    found = set()
    for member in members:
        manifest = Path(root) / "userland" / member / "Cargo.toml"
        if not manifest.is_file():
            raise Refused(f"workspace member {member} has no userland/{member}/Cargo.toml")
        name = program_name(manifest)
        if name:
            found.add(name)
    return found


def unplaced_programs(breenix, before_members, after_members, load, owned):
    """Programs the import adds that layout.tsv does not place. load(paths) reads
    Wonderland's files; each imported member's manifest and src/main.rs decide."""
    before = programs(breenix, before_members)
    imported = [member for member in after_members if member not in owned]
    wanted = [f"userland/{member}/{name}".encode()
              for member in imported for name in ("Cargo.toml", "src/main.rs")]
    with tempfile.TemporaryDirectory() as scratch:
        for path, data in load(wanted).items():
            target = Path(scratch) / os.fsdecode(path)
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(data)
        after = programs(scratch, imported)
    after |= programs(breenix, [member for member in after_members if member in owned])
    patterns, linked = placements(breenix)
    return sorted(name for name in after - before
                  if name not in linked and not any(fnmatch.fnmatchcase(name, p) for p in patterns))


# ----- the pin -----

def parse_pin(text):
    pin = {}
    for line in text.splitlines():
        key, _, value = line.partition(" ")
        pin[key] = value
    for key in ("commit", "digest", "repository"):
        if not pin.get(key):
            raise Refused(f"{show(PIN)} has no {key} line")
    return pin


def write_file(full, data, mode=0o644):
    """Write a regular file, never through a symlink (O_NOFOLLOW refuses one)."""
    descriptor = os.open(full, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_NOFOLLOW, mode)
    with os.fdopen(descriptor, "wb") as file:
        file.write(data)
    os.chmod(full, mode)


def write_pin(breenix, commit, value, repository, worktree):
    lines = [f"commit {commit}", f"digest {value}", f"repository {repository}"]
    if worktree:
        lines.append("worktree uncommitted edits included; pin a Wonderland commit before merging")
    write_file(os.path.join(os.fsencode(breenix), PIN), ("\n".join(lines) + "\n").encode())


# ----- import -----

def resolve_commit(repo, name):
    return git(repo, "rev-parse", "--verify", "--end-of-options", f"{name}^{{commit}}").decode().strip()


def write_entry(full, mode, data):
    if os.path.lexists(full):
        if os.path.isdir(full) and not os.path.islink(full):
            raise Refused(f"a directory is in the way of {show(full)}")
        os.unlink(full)
    os.makedirs(os.path.dirname(full), exist_ok=True)
    if mode == SYMLINK:
        os.symlink(data, full)
        return
    write_file(full, data, 0o755 if mode == EXECUTABLE else 0o644)


def refuse_unsafe_writes(breenix, rules, changed, removed):
    """Refuse, before anything is written, any destination the import would write or
    remove that is not a plain path under an import root, that would pass through a
    symlinked directory (and so leave the tree), or that would land on a directory that
    keeps files the import does not remove. The files the import writes itself (the
    manifest, the lock, and the pin) must not be symlinks or directories: the import
    never writes through a symlink. An imported path that is a symlink is replaced, not
    followed, as Wonderland's commit says."""
    base = os.fsencode(breenix)
    outputs = [MANIFEST, LOCK, PIN]
    destinations = [*changed, *removed, *outputs]
    for path in destinations:
        reason = rules.unsafe_destination(path)
        if reason:
            raise Refused(f"{reason}; the import writes only under {RULES}'s roots")
    for path in outputs:
        full = os.path.join(base, path)
        if os.path.islink(full):
            raise Refused(f"{show(path)} is a symlink in Breenix's tree; the import never "
                          f"writes through one")
        if os.path.isdir(full):
            raise Refused(f"{show(path)} is a directory in Breenix's tree; it must be a file")
    linked = {}
    for path in destinations:
        parts = path.split(b"/")[:-1]
        for depth in range(1, len(parts) + 1):
            prefix = b"/".join(parts[:depth])
            if prefix not in linked:
                linked[prefix] = os.path.islink(os.path.join(base, prefix))
            if linked[prefix]:
                raise Refused(f"{show(prefix)} is a symlink in Breenix's tree; the import "
                              f"writes only real directories")
    gone = set(removed)
    for path in changed:
        full = os.path.join(base, path)
        if not os.path.isdir(full) or os.path.islink(full):
            continue
        for directory, _, files in os.walk(full):
            kept = [name for name in files
                    if os.path.relpath(os.path.join(directory, name), base) not in gone]
            if kept:
                raise Refused(f"{show(path)} is a directory in Breenix's tree that keeps "
                              f"{show(os.path.join(directory, kept[0]))}")


def remove_empty_parents(breenix, path, rules):
    root = os.path.join(os.fsencode(breenix), rules.root_of(path).rstrip(b"/"))
    parent = os.path.dirname(os.path.join(os.fsencode(breenix), path))
    while len(parent) > len(root) and not os.listdir(parent):
        os.rmdir(parent)
        parent = os.path.dirname(parent)


def run_import(breenix, rules, source, commit, worktree):
    """source: (listing, contents or None, repo). Refuses before writing anything."""
    listing, contents, repo = source
    for root in rules.roots:
        if not any(path.startswith(root) for path in listing):
            raise Refused(f"Wonderland {commit[:12]} has no {show(root)}; the import would delete it")
    owned = sorted(show(path) for path in listing
                   if rules.is_owned(path) or rules.aliases_breenix(path))
    if owned:
        raise Refused(f"Wonderland {commit[:12]} contains Breenix's paths: {', '.join(owned[:10])}")
    if MANIFEST not in listing:
        raise Refused(f"Wonderland {commit[:12]} has no {show(MANIFEST)}")
    if listing[MANIFEST][0] != REGULAR:
        raise Refused(f"Wonderland {commit[:12]}'s {show(MANIFEST)} is not a regular, "
                      f"non-executable file")

    def load(paths):
        if contents is not None:
            return {path: contents[path] for path in paths if path in contents}
        oids = {path: listing[path][1] for path in paths if path in listing}
        blobs = read_blobs(repo, oids.values())
        return {path: blobs[oid] for path, oid in oids.items()}

    wonderland = load([MANIFEST])[MANIFEST]
    try:
        wonderland_text = wonderland.decode("utf-8")
    except UnicodeDecodeError:
        raise Refused("Wonderland's userland/Cargo.toml is not UTF-8, which TOML requires") from None
    overlay = read_text(Path(breenix) / os.fsdecode(OVERLAY), show(OVERLAY))
    manifest = compose(wonderland_text, overlay)
    owned_members, _ = parse_overlay(overlay)
    if sorted(owned_members) != sorted(rules.owned_packages(
            lambda path: (Path(breenix) / os.fsdecode(path)).is_file())):
        raise Refused(f"{show(OVERLAY)}'s members are not the owned packages of {RULES}")
    current_manifest = read_text(Path(breenix) / os.fsdecode(MANIFEST), show(MANIFEST))
    _, _, before_members = members_line(current_manifest, show(MANIFEST))
    _, _, after_members = members_line(manifest, show(MANIFEST))
    unplaced = unplaced_programs(breenix, before_members, after_members, load,
                                 set(owned_members))
    if unplaced:
        raise Refused(f"new programs with no placement in {LAYOUT}: {', '.join(unplaced)}. "
                      f"Add their bin or links rows first")

    imported = {path: entry for path, entry in listing.items() if rules.imported(path)}
    current, _ = worktree_listing(breenix, rules)
    base = os.fsencode(breenix)
    removed = sorted((path for path in current if rules.imported(path) and path not in imported),
                     reverse=True)
    changed = [path for path, entry in imported.items() if current.get(path) != entry]
    refuse_unsafe_writes(breenix, rules, changed, removed)
    for path in removed:
        os.unlink(os.path.join(base, path))
        remove_empty_parents(breenix, path, rules)
    data = load(changed)
    for path in sorted(changed):
        write_entry(os.path.join(base, path), imported[path][0], data[path])
    if manifest != current_manifest:
        write_file(os.path.join(base, MANIFEST), manifest.encode())
    result = subprocess.run(["cargo", "generate-lockfile", "--offline"], env=ENV,
                            cwd=Path(breenix) / "userland")
    if result.returncode != 0:
        raise Refused("cargo generate-lockfile failed; the files are imported, so fix the "
                      "manifest and run the import again")

    value = digest(listing, rules)
    after, _ = worktree_listing(breenix, rules)
    written = read_text(Path(breenix) / os.fsdecode(MANIFEST), show(MANIFEST))
    after = as_wonderland(after, split(written, overlay), object_format(breenix))
    if digest(after, rules) != value:
        paths, count = differences(listing, after, rules)
        raise Refused(f"after the import, {count} imported paths differ from Wonderland "
                      f"(a .gitignore rule may hide them): {', '.join(paths)}")
    write_pin(breenix, commit, value, rules.repository, worktree)
    print(f"wonderland-import: imported {commit[:12]}: {len(changed)} files written, "
          f"{len(removed)} removed, digest {value[:16]}")


# ----- the guard -----

def uncommitted(breenix, head, rules):
    """Paths under the roots where the working tree differs from HEAD's listing: a file
    whose bytes or mode are not HEAD's blob and mode, one of HEAD's files that is missing
    or reached through a symlinked directory, and a file HEAD lacks (ignored untracked
    files aside). It reads every file itself and never asks git whether one changed:
    git status passes over skip-worktree and assume-unchanged entries, and
    core.fileMode=false hides a mode change."""
    algorithm = object_format(breenix)
    top = os.fsencode(breenix)
    real_directories = {}

    def under_real_directories(path):
        parts = path.split(b"/")[:-1]
        for depth in range(1, len(parts) + 1):
            directory = b"/".join(parts[:depth])
            if directory not in real_directories:
                full = os.path.join(top, directory)
                real_directories[directory] = os.path.isdir(full) and not os.path.islink(full)
            if not real_directories[directory]:
                return False
        return True

    dirty = []
    for path in sorted(head.keys() | worktree_paths(breenix, rules)):
        entry = read_entry(os.path.join(top, path)) if under_real_directories(path) else None
        here = None if entry is None else (entry[0], object_id(entry[1], algorithm))
        if here != head.get(path):
            dirty.append(path)
    return dirty


def check(breenix, rules, repo):
    problems = []

    def attempt(step):
        try:
            return step()
        except Refused as error:
            problems.append(str(error))
            return None

    # The guard reads the committed tree, HEAD: its modes and blob IDs (git ls-tree) and
    # its blobs (git cat-file). Cargo's lock check below reads the working tree.
    head = attempt(lambda: commit_listing(breenix, "HEAD", rules)) or {}

    def committed_text(path):
        if path not in head:
            raise Refused(f"{show(path)} is not in HEAD")
        mode, oid = head[path]
        if mode == SYMLINK:
            raise Refused(f"{show(path)} is a symlink in HEAD; it must be a file")
        try:
            return read_blobs(breenix, [oid])[oid].decode("utf-8")
        except UnicodeDecodeError:
            raise Refused(f"{show(path)} in HEAD is not UTF-8, which it must be") from None

    def committed_file(path):
        return path in head and head[path][0] != SYMLINK

    for entry in rules.owned:
        present = (any(path.startswith(entry) for path in head) if entry.endswith(b"/")
                   else entry in head)
        if entry != PIN and not present:
            problems.append(f"{RULES} names {show(entry)}, which HEAD does not have")
    overlay = attempt(lambda: committed_text(OVERLAY))
    manifest = attempt(lambda: committed_text(MANIFEST))
    wonderland = None
    if overlay is not None and manifest is not None:
        wonderland = attempt(lambda: split(manifest, overlay))
        owned = attempt(lambda: parse_overlay(overlay)[0])
        packages = sorted(rules.owned_packages(committed_file))
        if owned is not None and sorted(owned) != packages:
            problems.append(f"{show(OVERLAY)}'s members {sorted(owned)} are not the owned "
                            f"packages of {RULES} {packages}")
    # Cargo reads the working tree; with a pin, the check below makes it HEAD's.
    result = subprocess.run(["cargo", "metadata", "--format-version", "1", "--offline", "--locked"],
                            cwd=Path(breenix) / "userland", env=ENV,
                            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    if result.returncode != 0:
        tail = result.stderr.decode(errors="backslashreplace").strip().splitlines()[-1:]
        problems.append(f"{show(LOCK)} is not what the manifest resolves to: {' '.join(tail)}")

    pin = attempt(lambda: parse_pin(committed_text(PIN))) if PIN in head else None
    if pin is not None:
        dirty = attempt(lambda: uncommitted(breenix, head, rules))
        if dirty:
            problems.append(f"the working tree differs from HEAD under the import roots: "
                            f"{', '.join(map(show, dirty[:10]))}; the guard checks the "
                            f"committed tree, so commit or discard these first")
        if "worktree" in pin:
            problems.append(f"{show(PIN)} pins a worktree with uncommitted edits; pin a commit")
        if pin["repository"] != rules.repository:
            problems.append(f"{show(PIN)} names {pin['repository']}, not {rules.repository}")
        if wonderland is not None:
            here = as_wonderland(head, wonderland, object_format(breenix))
            if digest(here, rules) != pin["digest"]:
                problems.append(f"imported paths or Wonderland's part of {show(MANIFEST)} differ "
                                f"from the pin {pin['commit'][:12]}: they change only through a "
                                f"Wonderland commit and a new pin"
                                + ("" if repo else "; run with --repo CLONE to list them"))
            if repo:
                def against_clone():
                    commit = resolve_commit(repo, pin["commit"])
                    theirs = commit_listing(repo, commit, rules)
                    if digest(theirs, rules) != pin["digest"]:
                        problems.append(f"{show(PIN)}'s digest is not that of {commit[:12]}")
                    paths, count = differences(theirs, here, rules)
                    if count:
                        problems.append(f"{count} pinned paths differ from {commit[:12]}: "
                                        f"{', '.join(paths)}")
                attempt(against_clone)
    elif PIN not in head:
        if os.path.lexists(os.path.join(os.fsencode(breenix), PIN)):
            problems.append(f"{show(PIN)} is not committed; the guard checks the committed "
                            f"tree, so commit the import first")
        elif attempt(lambda: git(breenix, "rev-list", "-1", "HEAD", "--", os.fsdecode(PIN)).strip()):
            problems.append(f"{show(PIN)} is gone, but Breenix's history has pinned Wonderland, "
                            f"and the guard checks imported paths only against a pin")
        if repo:
            problems.append(f"--repo needs a pin, and HEAD has no {show(PIN)}")

    for problem in problems:
        print(f"wonderland-import: {problem}", file=sys.stderr)
    if problems:
        return 1
    print("wonderland-import: guard passed: " + (
        f"the imported files match the pin {pin['commit'][:12]}" if pin else
        "no pin yet; the manifest is Wonderland's part plus the overlay, and the lock is current"))
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--commit", help="the Wonderland commit to import, from --repo")
    action.add_argument("--from", dest="worktree", type=Path, help="a Wonderland worktree to import")
    action.add_argument("--check", action="store_true", help="run the guard")
    action.add_argument("--split", action="store_true", help="print Wonderland's userland/Cargo.toml")
    action.add_argument("--owned-paths", action="store_true", help="print Breenix's paths under the roots")
    parser.add_argument("--repo", type=Path, help="a local clone of Wonderland, fetched beforehand")
    parser.add_argument("--breenix", type=Path, default=Path(__file__).resolve().parents[1],
                        help="the Breenix tree to import into or check (default: this one)")
    args = parser.parse_args(argv)
    if args.commit and not args.repo:
        parser.error("--commit needs --repo")
    if args.repo and not (args.commit or args.check):
        parser.error("--repo goes with --commit or --check")
    breenix = args.breenix.resolve()
    try:
        rules = load_rules(breenix)
        if args.check:
            return check(breenix, rules, args.repo)
        if args.owned_paths:
            for entry in rules.owned:
                sys.stdout.buffer.write(entry + b"\n")
            return 0
        if args.split:
            overlay = read_text(breenix / os.fsdecode(OVERLAY), show(OVERLAY))
            sys.stdout.write(split(read_text(breenix / os.fsdecode(MANIFEST), show(MANIFEST)), overlay))
            return 0
        if args.commit:
            if object_format(args.repo) != object_format(breenix):
                raise Refused("the clone and Breenix use different object formats")
            commit = resolve_commit(args.repo, args.commit)
            listing = commit_listing(args.repo, commit, rules)
            run_import(breenix, rules, (listing, None, args.repo), commit, worktree=False)
        else:
            tree = args.worktree.resolve()
            commit = resolve_commit(tree, "HEAD")
            listing, contents = worktree_listing(tree, rules)
            # Compare the files themselves with HEAD's, so a change git status does not
            # report (core.fileMode=false hides a mode change) still marks the pin.
            dirty = listing != commit_listing(tree, commit, rules)
            run_import(breenix, rules, (listing, contents, None), commit, worktree=dirty)
        return 0
    except Refused as error:
        print(f"wonderland-import: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
