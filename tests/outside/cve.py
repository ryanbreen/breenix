#!/usr/bin/env python3
"""Cases that replay published advisories against our commands.

Each case states the safe outcome by hand. It never records what GNU does,
because the pinned GNU build can have the same flaw. Run with --write after a
change here. It rewrites the cve- rows, fixtures, inputs, and goldens of every
suite below userland/ and tests/outside/SOURCES.tsv. With no option it checks
that those files match this table.
"""
import json
import os
import pathlib
import sys
import zlib

from hostile import (DIRECTORY, HARD, REGULAR, SYMLINK, Zip, ar, ar_member, bzip2_origin,
                     bzip2_runs, bzip2_selectors, cpio, deflate_crowded, deflate_far, gz,
                     lzma_alone, lzw, newc, pax, pax_record, tar, tar_header, tar_member, xz_blocks,
                     zipped)

ROOT = pathlib.Path(__file__).resolve().parents[2]
SOURCES = ROOT / "tests/outside/SOURCES.tsv"
RECORD = "https://www.cve.org/CVERecord?id="
CASES = []


def D(mode=0o755):
    return "directory", mode, b""


def F(data=b"", mode=0o644):
    return "file", mode, data


def L(target):
    return "symlink", 0, target


# An escape aims at a file inside the case's own directory but outside the
# extraction directory. The tree golden then shows whether it was reached.
KEPT = {b"outside": D(), b"outside/victim": F(b"original\n")}
PEN = {**KEPT, b"dest": D()}
BAIT = b"attacker\n"


def case(command, name, text, argv, *, files=None, stdin=None, out=b"", err=b"", status=0,
         tree=None, env=None, steps=None, timeout=None, times=None, issue="", source="manual"):
    """Add one case. `name` starts with the advisory, as in cve-2001-1267-parent. Its
    source is `gnu` only where the pinned reference was captured and gave this result."""
    CASES.append(dict(command=command, id=name, text=text, argv=argv, files=files, stdin=stdin,
                      out=out, err=err, status=status, tree=tree, env=env, steps=steps,
                      timeout=timeout, times=times or {}, issue=issue, source=source))


def visible(item):
    """Run a listing case with a terminal as standard output."""
    return {"BTEST_TERMINAL": "1", **item}


def advisory(name):
    return "CVE-" + "-".join(name.split("-")[1:3])


class Hex(bytes):
    """An argument that the manifest keeps in hex, such as a loopback URL."""


def native(value):
    if isinstance(value, str):
        return value
    if isinstance(value, Hex):
        return {"hex": value.hex()}
    try:
        text = value.decode("ascii")
        if text.isprintable():
            return text
    except UnicodeDecodeError:
        pass
    return {"hex": value.hex()}


def fixture(files, times):
    rows = []
    for name, (kind, mode, data) in sorted(files.items()):
        row = {"path": native(name), "kind": kind}
        if kind == "symlink":
            row["target"] = native(data)
        else:
            row["mode"] = f"{mode:o}"
        if kind == "file" and data:
            value = native(data)
            if isinstance(value, str):
                row["text"] = value
            elif data == data[:1] * len(data) and len(data) > 64:
                row.update(hex=data[:1].hex(), repeat=len(data))
            else:
                row["hex"] = value["hex"]
        if name in times:
            row["mtime"] = times[name]
        rows.append(row)
    return json.dumps({"entries": rows}, indent=1) + "\n"


def listing(tree):
    """The recorder's lines for exactly these paths.

    None means missing. The recorder names a missing path only when the case asks for it, and
    lists all of a directory, so a missing path inside one needs no line.
    """
    import hashlib
    roots = sorted({name.split(b"/")[0] for name in tree})
    rows = []
    for root in roots:
        for name in sorted((n for n in tree if n.split(b"/")[0] == root),
                           key=lambda n: n.split(b"/")):
            key = name.hex()
            if tree[name] is None:
                if name == root:
                    rows.append(f"{key} missing")
                continue
            kind, mode, data = tree[name]
            if kind == "directory":
                rows.append(f"{key} dir {mode:04o} self:self 0 - - -")
            elif kind == "file":
                digest = hashlib.sha256(data).hexdigest()
                rows.append(f"{key} file {mode:04o} self:self {len(data)} - - {digest}")
            else:
                rows.append(f"{key} symlink 0777 self:self {len(data)} {data.hex()} - -")
    return [native(r) for r in roots], "".join(row + "\n" for row in rows).encode()


# --- tar -------------------------------------------------------------------

def unpack(name, text, archive, *, argv=("-xf", "-", "-C", "dest"), files=PEN, dest=None,
           err=b"", status=0, **more):
    tree = {**KEPT, b"dest": D(), **(dest or {})}
    case("tar", name, text, list(argv), files=files, stdin=archive, err=err, status=status,
         tree=tree, **more)


REFUSED = b"{prog}: member escapes extraction directory\n"
THROUGH = b"{prog}: symbolic link in member path\n"
ONE = {b"dest/plain": F(b"kept\n")}
PLAIN = tar_member(b"plain", b"kept\n")
# Breenix refuses to open a link as a directory with a different error number.
OPEN_ERROR = "breenix https://github.com/ryanbreen/breenix/issues/4238"

unpack("cve-2025-45582-second-archive", "an earlier extraction left a link that leads out of the tree",
       tar(tar_member(b"link/victim", BAIT), PLAIN),
       files={**PEN, b"dest/link": L(b"../outside")},
       dest={b"dest/link": L(b"../outside"), **ONE}, err=b"{prog}: Not a directory (os error 20)\n", status=2,
       issue=OPEN_ERROR)
unpack("cve-2025-45582-one-archive", "a link member and a file below it arrive in the same archive",
       tar(tar_member(b"link", kind=SYMLINK, link=b"../outside"), tar_member(b"link/victim", BAIT), PLAIN),
       dest={b"dest/link": L(b"../outside"), **ONE}, err=THROUGH, status=2)
unpack("cve-2016-6321-requested-name", "the requested name is a prefix of a name that climbs out",
       tar(tar_member(b"etc/motd/../../../outside/victim", BAIT)),
       argv=("-xf", "-", "-C", "dest", "etc/motd"), err=REFUSED, status=2)
unpack("cve-2001-1267-parent", "a member name starts with a parent component",
       tar(tar_member(b"../outside/victim", BAIT), PLAIN), dest=ONE, err=REFUSED, status=2)
unpack("cve-2002-0399-rooted-parent", "a leading slash hides a parent component",
       tar(tar_member(b"/../outside/victim", BAIT), PLAIN), dest=ONE, err=REFUSED, status=2)
unpack("cve-2002-1216-link-then-file", "a file member reuses the name of a link member",
       tar(tar_member(b"victim", kind=SYMLINK, link=b"../outside/victim"), tar_member(b"victim", BAIT)),
       dest={b"dest/victim": F(BAIT)})
unpack("cve-2005-1918-inner-parent", "parent components follow a rooted prefix",
       tar(tar_member(b"/a/../../outside/victim", BAIT), PLAIN), dest=ONE, err=REFUSED, status=2)
unpack("cve-2007-4131-double-slash", "parent components follow a doubled slash",
       tar(tar_member(b"a//..//../outside/victim", BAIT), PLAIN), dest=ONE, err=REFUSED, status=2)
unpack("cve-2007-4131-link-target", "a hard link names a target above the tree after a doubled slash",
       tar(tar_member(b"copy", kind=HARD, link=b"a//../../outside/victim"), PLAIN),
       dest=ONE, err=REFUSED, status=2)
unpack("cve-2006-6097-names-record", "an obsolete name table record asks for a link",
       tar(tar_member(b"names", b"Symlink ../outside to link\n", kind=b"N"),
           tar_member(b"link/victim", BAIT)), dest=None, err=b"{prog}: unknown tar member type\n", status=2)
unpack("cve-2006-0300-record-length", "an extended header record claims more bytes than it has",
       tar(pax(b"99999999999999999999 path=../outside/victim\n"), PLAIN), err=b"{prog}: invalid archive number\n", status=2)
unpack("cve-2019-9923-sparse-map", "a sparse extended header has a map that is not a number list",
       tar(pax(pax_record(b"GNU.sparse.major", b"1") + pax_record(b"GNU.sparse.minor", b"0")
               + pax_record(b"GNU.sparse.realsize", b"4096")),
           tar_member(b"sparse", b"x" * 512)), err=b"{prog}: sparse number too long\n", status=2)
unpack("cve-2021-20193-long-name-size", "a long name record claims eight gigabytes",
       tar(tar_header(b"././@LongLink", 0o77777777777, kind=b"L")), err=b"{prog}: archive metadata too large\n", status=2)
unpack("cve-2022-48303-blank-time", "an old header has only blanks in the time field",
       tar(tar_member(b"plain", b"kept\n", mtime=b" " * 12, magic=b"")), dest=ONE, err=b"", status=0)
unpack("cve-2023-39804-attribute-name", "an extended attribute record has no attribute name",
       tar(pax(pax_record(b"SCHILY.xattr.", b"x") + pax_record(b"SCHILY.xattr", b"x")), PLAIN),
       dest=ONE, argv=("-x", "--xattrs", "-f", "-", "-C", "dest"), err=b"", status=0)
unpack("cve-2005-2541-set-id", "a member carries the set-user-ID and set-group-ID bits",
       tar(tar_member(b"tool", b"#!\n", mode=0o6755)), dest={b"dest/tool": F(b"#!\n", 0o755)})
unpack("cve-2007-4476-long-prefix", "a name consists of more than a thousand parent components",
       tar(pax(pax_record(b"path", b"../" * 1300 + b"outside/victim")), tar_member(b"x", BAIT), PLAIN),
       dest=ONE, err=REFUSED, status=2)
unpack("cve-2011-5325-hard-link", "a hard link reaches a file outside the tree through a link member",
       tar(tar_member(b"way", kind=SYMLINK, link=b"../outside"),
           tar_member(b"copy", kind=HARD, link=b"way/victim"), tar_member(b"copy", BAIT)),
       dest={b"dest/way": L(b"../outside"), b"dest/copy": F(BAIT)}, err=b"{prog}: hard link target is not an extracted file\n", status=2)

# The last sequence starts with U+009B, the one-character form of ESC and [.
HIDING = b"shown\r\x1b[2K\xc2\x9b1A"
SHOWN = b"shown\\r\\033[2K\\302\\2331A"
CARET = b"shown^M^[[2K\\302\\2331A"
case("tar", "cve-2025-46394-list-name", "a member name erases its own line in a listing",
     ["-tf", "-"], stdin=tar(tar_member(HIDING, b"")), out=SHOWN + b"\n")
case("tar", "cve-2025-46394-list-target", "a link target and the owner names erase the listing line",
     ["-tvf", "a.tar"], env=visible({"TZ": "UTC"}),
     files={b"a.tar": F(tar(tar_member(b"link", kind=SYMLINK, link=HIDING, user=b"u\x1b[2K",
                                       group=b"g\x1b[1A")))},
     out=b"lrw-r--r-- u\\033[2K/g\\033[1A 0 1970-01-01 00:00 link -> " + SHOWN + b"\n")
case("tar", "cve-2025-46394-extract-name", "a member name erases its own line during extraction",
     ["-xvf", "-", "-C", "dest"], stdin=tar(tar_member(HIDING, b"")), files=PEN,
     out=SHOWN + b"\n", tree={**PEN, b"dest/" + HIDING: F()})

# --- cpio ------------------------------------------------------------------


def copy_in(name, text, archive, *, argv=("-id", "-D", "dest"), files=PEN, dest=None, err=None,
            status=0, **more):
    case("cpio", name, text, list(argv), files=files, stdin=archive, err=err, status=status,
         tree={**KEPT, b"dest": D(), **(dest or {})}, **more)


LINK = 0o120777
copy_in("cve-2015-1197-link-member", "a file member passes through a link member",
        cpio(newc(b"link", b"../outside", LINK), newc(b"link/victim", BAIT, inode=2)),
        argv=("-id", "--no-absolute-filenames", "-D", "dest"),
        dest={b"dest/link": L(b"../outside")}, status=2,
     err=b"1 block\n{prog}: symbolic link in member path\n")
copy_in("cve-2023-7207-existing-link", "a file member passes through a link that is already there",
        cpio(newc(b"link/victim", BAIT)), files={**PEN, b"dest/link": L(b"../outside")},
        argv=("-id", "--no-absolute-filenames", "-D", "dest"),
        dest={b"dest/link": L(b"../outside")}, status=2,
     err=b"1 block\n{prog}: Not a directory (os error 20)\n", issue=OPEN_ERROR)
copy_in("cve-2014-9112-huge-link", "a link member claims a target of four gigabytes",
        cpio(newc(b"link", b"x", LINK, size=0xFFFFFFFF)), status=2,
     err=b"{prog}: archive metadata too large\n")
copy_in("cve-2016-2037-empty-name", "a member name has no bytes, not even its terminator",
        cpio(newc(b"", BAIT, namesize=0)), status=2,
     err=b"{prog}: unterminated cpio name\n")
copy_in("cve-2005-1229-parent", "a member name starts with a parent component",
        cpio(newc(b"../outside/victim", BAIT)), status=2,
     err=b"1 block\n{prog}: member escapes extraction directory\n")
copy_in("cve-2023-39810-rooted-parent", "a rooted member name climbs out with parent components",
        cpio(newc(b"/a/../../outside/victim", BAIT)), status=2,
     err=b"1 block\n{prog}: member escapes extraction directory\n")
copy_in("cve-2010-4226-link-then-file", "a file member reuses the name of a link member",
        cpio(newc(b"victim", b"../outside/victim", LINK), newc(b"victim", BAIT, inode=2)),
        argv=("-idu", "-D", "dest"), dest={b"dest/victim": F(BAIT)},
     err=b"1 block\n")
case("cpio", "cve-2025-46394-list-name", "a member name erases its own line in a listing",
     ["-itF", "a.cpio"], files={b"a.cpio": F(cpio(newc(HIDING)))}, env=visible({}),
     out=SHOWN + b"\n", err=b"1 block\n")

# --- unzip -----------------------------------------------------------------


def expand(name, text, archive, *, argv=("-q", "a.zip", "-d", "dest"), files=PEN, dest=None,
           err=None, status=2, **more):
    case("unzip", name, text, list(argv), files={**files, b"a.zip": F(archive)}, err=err,
         status=status, tree={**KEPT, b"dest": D(), **(dest or {})}, **more)


expand("cve-2001-1268-parent", "a member name starts with a parent component",
       Zip().add(b"../outside/victim", BAIT).done(), argv=("-oq", "a.zip", "-d", "dest"),
     err=b"{prog}: member escapes extraction directory\n")
expand("cve-2001-1269-rooted", "a member name starts at the root",
       Zip().add(b"/cve-2001-1269/victim", BAIT).done(),
     err=b"{prog}: absolute ZIP member name\n")
expand("cve-2003-0282-split-dots", "a control byte separates the two dots of a parent component",
       Zip().add(b".\1./outside/victim", BAIT).done(), argv=("-oq", "a.zip", "-d", "dest"),
       dest={b"dest/.\1.": D(), b"dest/.\1./outside": D(), b"dest/.\1./outside/victim": F(BAIT)},
       err=b"", status=0)
expand("cve-2019-13232-shared-data", "two members use the same compressed bytes",
       Zip().add(b"a", b"x" * 100).add(b"a", b"x" * 100, offset=0).done(),
     err=b"{prog}: overlapping ZIP entries\n")
expand("cve-2025-11001-link-member", "a file member passes through a link member",
       Zip().add(b"link", b"../outside", mode=LINK).add(b"link/victim", BAIT).done(),
       argv=("-oq", "a.zip", "-d", "dest"),
     err=b"{prog}: symbolic link in ZIP member path\n")
expand("cve-2025-11001-existing-link", "a file member passes through a link that is already there",
       Zip().add(b"link/victim", BAIT).done(), files={**PEN, b"dest/link": L(b"../outside")},
       argv=("-oq", "a.zip", "-d", "dest"), dest={b"dest/link": L(b"../outside")},
     err=b"{prog}: Not a directory (os error 20)\n", issue=OPEN_ERROR)
expand("cve-2014-8139-short-extra", "an extra field ends inside its own header",
       Zip().add(b"a", b"data\n", extra=b"\1\0\x20").done(),
     err=b"{prog}: short ZIP field\n")
expand("cve-2014-8140-extra-size", "an extra field block is longer than the extra field",
       Zip().add(b"a", b"data\n", extra=b"EA\xff\xff" + b"\1\0\0\0").done(),
     err=b"{prog}: short ZIP field\n")
expand("cve-2014-8141-zip64-extra", "the sizes are in a Zip64 field that is too short for them",
       Zip().add(b"a", b"data\n", size=0xFFFFFFFF, packed=0xFFFFFFFF, extra=b"\1\0\4\0abcd").done(),
     err=b"{prog}: short ZIP field\n")
expand("cve-2014-9636-stored-size", "a stored member has different packed and plain sizes",
       Zip().add(b"a", b"data\n", size=2).done(),
     err=b"{prog}: inconsistent ZIP sizes\n")
expand("cve-2015-7696-short-encrypted", "an encrypted member is shorter than its encryption header",
       Zip().add(b"a", b"abc", flags=1).done(),
     err=b"{prog}: ZIP encryption is not supported\n")
expand("cve-2018-1000035-encrypted", "an encrypted member asks for a password",
       Zip().add(b"a", b"0" * 20, flags=1, size=8).done(),
     err=b"{prog}: ZIP encryption is not supported\n")
expand("cve-2015-7697-empty-bzip2", "a bzip2 member has no compressed bytes",
       Zip().add(b"a", raw=b"", method=12, size=5, crc=1).done(),
     err=b"{prog}: invalid bzip2 data\n")
expand("cve-2008-0888-crowded-codes", "a deflated member has an impossible code table",
       Zip().add(b"a", raw=deflate_crowded(), method=8, size=5, crc=1).done(),
     err=b"{prog}: invalid compressed data--format violated\n")
expand("cve-2015-9261-far-match", "a deflated member copies from before its first byte",
       Zip().add(b"a", raw=deflate_far(), method=8, size=5, crc=1).done(),
     err=b"{prog}: invalid compressed data--format violated\n")
expand("cve-2018-18384-list-sizes", "a member claims four gigabytes packed into nothing",
       Zip().add(b"a", raw=b"", method=8, size=5, packed=0xFFFFFFFE, crc=1).done(),
       argv=("-l", "a.zip"),
     err=b"{prog}: overlapping ZIP entries\n")
expand("cve-2021-4217-unicode-name", "a Unicode name field with the right checksum holds invalid bytes, and the header name stays",
       Zip().add(b"a", b"data\n", extra=b"up\x08\0\1" + zlib.crc32(b"a").to_bytes(4, "little") + b"\xff\xfe\xfd").done(),
       dest={b"dest/a": F(b"data\n")}, err=b"", status=0)
case("unzip", "cve-2022-0529-odd-name", "a name marked as UTF-8 holds bytes that are not UTF-8",
     ["-lqq", "a.zip"], files={b"a.zip": F(Zip().add(b"a\xff\xc3\x28\xe2\x82", b"", flags=0x800).done())},
     out=b"        0  1980-01-01 00:00   a\xff\xc3(\xe2\x82\n")
case("unzip", "cve-2022-0530-odd-local-name", "the directory and local records disagree on the name",
     ["-p", "a.zip"],
     files={b"a.zip": F(Zip().add(b"abc", b"data\n").done().replace(b"abc", b"\xff\xfe\xfd", 1))},
     err=b"{prog}: invalid ZIP directory\n", status=2)
case("unzip", "cve-2005-4667-long-argument", "a member argument has 8,000 bytes",
     ["-l", "a.zip", "a" * 8000], files={b"a.zip": F(Zip().add(b"a").done())},
     err=b"{prog}: no matching ZIP member\n", status=2)
case("unzip", "cve-2025-46394-list-name", "a member name erases its own line in a listing",
     ["-lqq", "a.zip"], files={b"a.zip": F(Zip().add(HIDING).done())}, env=visible({}),
     out=b"        0  1980-01-01 00:00   " + CARET + b"\n")
case("unzip", "cve-2025-46394-extract-name", "a member name and the comment erase lines during extraction",
     ["a.zip", "-d", "dest"], env=visible({}),
     files={**PEN, b"a.zip": F(Zip().add(HIDING).done(comment=b"c\x1b[2K"))},
     out=b"Archive:  a.zip\nc^[[2K\n extracting: dest/" + CARET + b"\n",
     tree={**PEN, b"dest/" + HIDING: F()})

# --- gzip family -----------------------------------------------------------

case("gzip", "cve-2005-1228-parent-name", "the stored name climbs out of the directory",
     ["-dN", "dest/a.gz"], files={**PEN, b"dest/a.gz": F(gz(BAIT, b"../outside/victim"))},
     tree={**PEN, b"dest/victim": F(BAIT)})
case("gzip", "cve-2005-1228-rooted-name", "the stored name starts at the root",
     ["-dN", "dest/a.gz"], files={**PEN, b"dest/a.gz": F(gz(BAIT, b"/cve-2005-1228/victim"))},
     tree={**PEN, b"dest/victim": F(BAIT)})
case("gzip", "cve-2010-0001-first-code", "an LZW stream starts with a code that has no entry",
     ["-dc"], stdin=lzw([300, 300, 300]), err=b"\n{prog}: stdin: corrupt input.\n", status=1)
case("gzip", "cve-2006-4334-huffman-tree", "a pack stream holds only its magic number",
     ["-dc"], stdin=b"\x1f\x1e" + b"\xff" * 30, err=b"{prog}: stdin: pack format is unsupported\n", status=1)
case("gzip", "cve-2006-4335-lzh-table", "an LZH stream holds a full code table",
     ["-dc"], stdin=b"\x1f\xa0" + b"\xff" * 64, err=b"{prog}: stdin: SCO compress -H format is unsupported\n", status=1)
case("gzip", "cve-2009-2624-crowded-codes", "a deflate block has an impossible code table",
     ["-dc"], stdin=gz(b"")[:10] + deflate_crowded() + b"\0" * 8, err=b"\n{prog}: stdin: invalid compressed data--format violated\n", status=1)
case("gzip", "cve-2021-28831-far-match", "a deflate block copies from before its first byte",
     ["-dc"], stdin=gz(b"")[:10] + deflate_far() + b"\0" * 8, err=b"\n{prog}: stdin: invalid compressed data--format violated\n", status=1)
case("uncompress", "cve-2006-1168-clear-code", "an LZW stream clears its table before using it",
     ["-c"], stdin=lzw([256, *[0] * 7, 257, 258]),
     err=b"\ngzip: stdin: corrupt input.\n", status=1)
case("uncompress", "cve-2001-1413-long-name", "the file argument has 5,000 bytes",
     ["-c", "a" * 5000], err=b"gzip: " + b"a" * 5000 + b": File name too long\n", status=1)

NEWLINES = b"a\nw pwned\n;echo x >pwned;.gz"
SHELL = b"a|;echo x >pwned;&.gz"
UNTOUCHED = {b"pwned": None}


def hostile_name(command, name, text, file, argv, files, out, **more):
    case(command, name, text, argv, files={file: F(zipped(b"hit\n")), **files}, out=out,
         tree=UNTOUCHED, **more)


hostile_name("zgrep", "cve-2022-1271-newline-name", "a file name holds newlines, text, and a file to write",
             NEWLINES, ["-H", "hit", NEWLINES], {}, NEWLINES + b":hit\n")
hostile_name("zgrep", "cve-2005-0758-shell-name", "a file name holds shell metacharacters",
             SHELL, ["-H", "hit", SHELL], {}, SHELL + b":hit\n")
hostile_name("zgrep", "cve-2015-4035-semicolon-name", "a file name holds a semicolon and a command",
             b"a;echo x >pwned", ["-H", "hit", b"a;echo x >pwned"], {}, b"a;echo x >pwned:hit\n")
hostile_name("zdiff", "cve-2022-1271-newline-name", "a file name holds newlines, text, and a file to write",
             NEWLINES, [NEWLINES, "b"], {b"b": F(b"miss\n")}, b"1c1\n< hit\n---\n> miss\n", status=1)
hostile_name("zcmp", "cve-2005-0758-shell-name", "a file name holds shell metacharacters",
             SHELL, ["-s", SHELL, "b"], {b"b": F(b"miss\n")}, b"", status=1)
hostile_name("zless", "cve-2022-1271-newline-name", "a file name holds newlines, text, and a file to write",
             NEWLINES, [NEWLINES], {}, b"hit\n")
hostile_name("zmore", "cve-2022-1271-newline-name", "a file name holds newlines, text, and a file to write",
             NEWLINES, [NEWLINES], {}, b"hit\n")
case("zforce", "cve-2022-1271-newline-name", "a file name holds newlines, text, and a file to write",
     [NEWLINES[:-3]], files={NEWLINES[:-3]: F(zipped(b"hit\n"))},
     out=NEWLINES[:-3] + b" -- replaced with " + NEWLINES + b"\n",
     tree={**UNTOUCHED, NEWLINES: F(zipped(b"hit\n")), NEWLINES[:-3]: None})
COMPRESSED = lzw([104, 105, 10])
case("znew", "cve-2003-0367-planted-link", "the new name is a link to another file", ["-f", "dest/a.Z"],
     files={**PEN, b"dest/a.Z": F(COMPRESSED), b"dest/a.gz": L(b"../outside/victim")},
     times={b"dest/a.Z": 1},
     tree={**PEN, b"dest/a.gz": F(bytes.fromhex("1f8b080801000000000361 00cbc8e402007a7a6fed03000000"))})
case("znew", "cve-2003-0367-dangling-link", "the new name is a link to a file that does not exist",
     ["dest/a.Z"], err=b"{prog}: 'dest/a.Z': File exists\n", status=1,
     files={**PEN, b"dest/a.Z": F(COMPRESSED), b"dest/a.gz": L(b"../outside/new")},
     tree={**PEN, b"dest/a.Z": F(COMPRESSED), b"dest/a.gz": L(b"../outside/new")})
case("gzexe", "cve-1999-1332-planted-link", "the backup name is a link to another file", ["-d", "dest/run"],
     files={**PEN, b"dest/run": F(b"#!/bin/sh\n" + zipped(b"hit\n"), 0o755),
            b"dest/run~": L(b"../outside/victim")},
     tree={**PEN, b"dest/run": F(b"hit\n", 0o755),
           b"dest/run~": F(b"#!/bin/sh\n" + zipped(b"hit\n"), 0o755)})

# --- bzip2, xz, lzma, and lzop ----------------------------------------------

DAMAGED = b"""
{prog}: Data integrity error when decompressing.
\tInput file = (stdin), output file = (stdout)

It is possible that the compressed file(s) have become corrupted.
You can use the -tvv option to test integrity of such files.

You can use the `bzip2recover' program to attempt to recover
data from undamaged sections of corrupted files.

"""
case("bzip2", "cve-2019-12900-many-selectors", "a block declares 32,767 selectors", ["-dc"],
     stdin=bzip2_selectors(b"hello\n", 32767), out=b"hello\n")
case("bzip2", "cve-2010-0405-long-run", "run symbols add up past every integer size", ["-dc"],
     stdin=bzip2_runs(120), err=DAMAGED, status=2)
case("bzip2", "cve-2017-15873-long-block", "a run fills more than the block holds", ["-dc"],
     stdin=bzip2_runs(24), err=DAMAGED, status=2)
case("bzip2", "cve-2008-1372-origin", "the origin of a block lies past its end", ["-dc"],
     stdin=bzip2_origin(b"hello\n", 0xFFFFFF), err=DAMAGED, status=2)
case("bzip2", "cve-2005-1260-bomb", "a few bytes expand to eight million", ["-tv", "bomb.bz2"],
     files={b"bomb.bz2": F(__import__("bz2").compress(b"\0" * 8_000_000))},
     err=b"  bomb.bz2: ok\n", timeout=20000)
BOMB = __import__("lzma").compress(b"\0" * 8_000_000)
case("xz", "cve-2020-22916-bomb", "a few bytes expand to eight million", ["-t", "bomb.xz"],
     files={b"bomb.xz": F(BOMB)}, timeout=20000)
case("xz", "cve-2025-31115-threads", "a worker of the threaded decoder meets a damaged block", ["-dc", "-T2"],
     stdin=xz_blocks(b"a" * 4096, b"b" * 4096, b"c" * 4096, damaged=1), out=b"a" * 4096,
     err=b"{prog}: (stdin): Compressed data is corrupt\n", status=1)
case("unlzma", "cve-2021-42374-first-match", "a stream copies from before its first byte", ["-c"],
     stdin=lzma_alone(100, body=b"\0" + b"\xff" * 40), err=b"{prog}: (stdin): Compressed data is corrupt\n", status=1)
case("unlzma", "cve-2021-42374-dictionary", "a header asks for a four-gigabyte dictionary", ["-c"],
     stdin=lzma_alone(100, dictionary=0xFFFFFFFF), err=b"{prog}: (stdin): Unexpected end of input\n", status=1,
     out=b"\0" * 52)
# --- less ------------------------------------------------------------------

OPENED = b"a\n;echo x >pwned;'\"$(echo x >pwned)"
case("less", "cve-2024-32487-newline-name", "a preprocessor gets a name with a newline and a command",
     [OPENED], files={OPENED: F(b"hit\n")}, env={"LESSOPEN": "|printf '%%s\\n' %s"},
     out=OPENED + b"\n", tree=UNTOUCHED)


# The terminal settings that the recorder prints around each screen.
KEYS = "3:1c:7f:15:4:0:1:0:"
COOKED = f"500:5:bf:8a3b:0:{KEYS}11:13:1a:0:12:f:17:16:0:0:0"


def page(text, *rows):
    """Show a two-line file in a 6-row window. `rows` is the whole screen."""
    during = f"500:1805:bf:8a01:0:{KEYS}0:0:1a:0:12:0:17:0:0:0:0"
    shown = "".join(f"{number}|{row}\n" for number, row in enumerate(rows, 1) if row)
    return dict(env={"TERM": "xterm"}, files={b"page": F(text)},
                out=(f"before 6x60 {COOKED}\nduring 6x60 {during}\n"
                     f"screen 6x60 cursor 6 {len(rows[-1]) + 1} visible true\n{shown}"
                     f"after 6x60 {COOKED}\nscreen 6x60 cursor 1 1 visible true\n").encode(),
                steps=[{"resize": True, "rows": 6, "cols": 60},
                       {"wait": "(END)", "row": 6, "any_col": True}, {"screen": True},
                       {"send": "q"}, {"exit": True}])


case("less", "cve-2022-46663-open-link", "an unfinished hyperlink hides a title change, and a one-character CSI clears the screen",
     ["-R", "page"], **page(b"a\x1b]8;;x\x1b]0;owned\x07b\x1b[2Jc\xc2\x9b2Jd\nend\n",
                            "", "", "", "a^[]8;;x^[]0;owned^Gb^[[2Jc<U+009B>2Jd", "end", "page (END)"))
case("less", "cve-2014-9488-odd-bytes", "a line holds cut and overlong UTF-8 sequences",
     ["page"], **page(b"a\xf8\x88\xc0\xafb\xe2\x82\nend\n",
                      "", "", "", "a<F8><88><C0><AF>b<E2><82>", "end", "page (END)"))
case("less", "cve-2022-46663-struck-escape", "a backspace before ESC hides it from the check for controls",
     ["page"], **page(b"ax\b\x1b[2Jb\nend\n", "", "", "", "a^[[2Jb", "end", "page (END)"))
case("less", "cve-2022-46663-struck-csi", "a one-character CSI is on either side of a backspace",
     ["-R", "page"], **page(b"ax\b\xc2\x9b2Jb\xc2\x9b\b_2Jc\nend\n",
                            "", "", "", "a<U+009B>2Jb<U+009B>^H_2Jc", "end", "page (END)"))
case("less", "cve-2014-9488-struck-byte", "a byte that is not UTF-8 is on either side of a backspace",
     ["page"], **page(b"ax\b\xffb\xff\b_c\nend\n",
                      "", "", "", "a<FF>b<FF>^H_c", "end", "page (END)"))

# --- coreutils ---------------------------------------------------------------

LINES = b"a" * 1500 + b"\n" + b"b" * 900 + b"\n" + b"c\n"
case("split", "cve-2024-0684-line-bytes", "lines are longer than the buffer for --line-bytes",
     ["--line-bytes=1024"], stdin=LINES,
     tree={b"xaa": F(b"a" * 1024), b"xab": F(b"a" * 476 + b"\n"), b"xac": F(b"b" * 900 + b"\nc\n")})
MAX = str(2 ** 64 - 1)
case("sort", "cve-2025-5278-old-key", "an obsolete key skips the largest possible character count",
     ["+0." + MAX], stdin=b"b\na\n", out=b"a\nb\n",
     env={"_POSIX2_VERSION": "199209"})
case("sort", "cve-2025-5278-old-field", "an obsolete key skips the largest possible field count",
     ["+" + MAX], stdin=b"b\na\n", out=b"a\nb\n",
     env={"_POSIX2_VERSION": "199209"})
case("sort", "cve-2025-5278-last-key", "an obsolete key skips one character less than the largest count",
     ["+0." + str(2 ** 64 - 2)], stdin=b"b\na\n", out=b"a\nb\n",
     env={"_POSIX2_VERSION": "199209"})
case("sort", "cve-2025-5278-new-key", "a key starts at the largest possible character",
     ["-k1." + MAX + ",1." + MAX], stdin=b"b\na\n", out=b"a\nb\n")
WIDE = "\u00e9".encode() * 60_000
case("sort", "cve-2015-4041-wide-key", "keys are long runs of two-byte characters",
     ["-f", "-k1,1"], stdin=WIDE + b"b\n" + WIDE + b"a\n", out=WIDE + b"a\n" + WIDE + b"b\n")
case("sort", "cve-2015-4042-ignored-key", "a long key loses every byte to -i",
     ["-i", "-k1,1", "-s"], stdin=b"\1" * 200_000 + b"\nb\n", out=b"\1" * 200_000 + b"\nb\n")
case("sort", "cve-2013-0221-dictionary", "a 300,000-byte line goes through dictionary order",
     ["-d"], stdin=b"b" * 300_000 + b"\na\n", out=b"a\n" + b"b" * 300_000 + b"\n")
case("uniq", "cve-2013-0222-long-line", "two 300,000-byte lines differ only in case", ["-i"],
     stdin=b"x" * 300_000 + b"\n" + b"X" * 300_000 + b"\n", out=b"x" * 300_000 + b"\n")
case("join", "cve-2013-0223-long-field", "a 300,000-byte join field matches without case", ["-i", "-", "b"],
     stdin=b"x" * 300_000 + b" 1\n", files={b"b": F(b"X" * 300_000 + b" 2\n")},
     out=b"x" * 300_000 + b" 1 2\n")
case("date", "cve-2014-9471-broken-zone", "a TZ prefix in the date string has too many quotes",
     ['--date=TZ="123"345" @1'], err="{prog}: invalid date ‘TZ=\"123\"345\" @1’\n".encode(), status=1)
case("date", "cve-2017-7476-long-zone", "the zone name has 5,000 letters",
     ["-d", "@1", "+%s"], env={"TZ": "A" * 5000 + "0"}, out=b"1\n")
case("touch", "cve-2014-9471-broken-zone", "a TZ prefix in the date string has too many quotes",
     ["--date=TZ=\"123\"345\" @1", "new"], status=1, tree={b"new": None},
     err="{prog}: invalid date format ‘TZ=\"123\"345\" @1’\n".encode())
case("ls", "cve-2003-0853-width", "the line width is the largest possible number",
     ["-C", "-w", MAX, "d"], files={b"d": D(), b"d/a": F(), b"d/b": F()}, out=b"a  b\n")
case("ls", "cve-2003-0854-width-memory", "a line of two billion columns must not cost memory",
     ["-x", "-w", "2147483647", "d"], files={b"d": D(), b"d/a": F(), b"d/b": F()}, out=b"a  b\n")
case("cp", "cve-2007-4998-same-name", "the second source writes through a link from the first",
     ["-a", "one/victim", "two/victim", "dest"], err=b"{prog}: will not overwrite just-created 'dest/victim' with 'two/victim'\n", status=1,
     files={**PEN, b"one": D(), b"one/victim": L(b"../outside/victim"), b"two": D(),
            b"two/victim": F(BAIT)},
     tree=KEPT)

# --- patch -----------------------------------------------------------------


def edit(name, text, diff, *, argv=("-p0",), files=None, dest=None, status=2, out=b"", err=b"", **more):
    files = {**PEN, **(files or {})}
    case("patch", name, text, ["-d", "dest", *argv], files=files, stdin=diff, out=out, err=err,
         status=status, tree={**files, b"dest/pwned": None, b"pwned": None, **(dest or {})}, **more)


def adding(old, new, line=b"attacker", head=b""):
    return head + b"--- " + old + b"\n+++ " + new + b"\n@@ -0,0 +1 @@\n+" + line + b"\n"


def changing(old, new, head=b""):
    return head + b"--- " + old + b"\n+++ " + new + b"\n@@ -1 +1 @@\n-original\n+attacker\n"


NOTE = {b"dest/note": F(b"one\n")}
GARBAGE = b"{prog}: **** Only garbage was found in the patch input.\n"
SKIPPED = b"Skipping patch with no usable file name.\n"
IRREGULAR = b"{prog}: **** not a regular file\n"
STARTED = b"patching file note\n"
edit("cve-2018-1000156-ed-command", "an ed script runs a command", b"1c\ntwo\n.\n!echo x >pwned\n",
     argv=("-e", "note"), files=NOTE,
     err=GARBAGE)
edit("cve-2018-20969-ed-read", "an ed script reads from a command", b"r !echo x >pwned\n",
     argv=("-e", "note"), files=NOTE,
     err=GARBAGE)
edit("cve-2018-20969-ed-write", "an ed script writes to another file", b"w ../outside/victim\n",
     argv=("-e", "note"), files=NOTE,
     err=GARBAGE)
METAL = b"note;echo x >pwned;"
edit("cve-2019-13638-shell-name", "an ed diff names a file that holds a command",
     b"--- " + METAL + b"\n+++ " + METAL + b"\n1c\ntwo\n.\n", files={b"dest/" + METAL: F(b"one\n")},
     err=GARBAGE,
     out=b"patching file " + METAL + b"\n")
edit("cve-2019-13636-target-link", "the file to patch is a link",
     changing(b"note", b"note"), files={b"dest/note": L(b"../outside/victim")},
     out=SKIPPED,
     status=1)
edit("cve-2019-13636-reject-link", "the reject file name is a link",
     b"--- note\n+++ note\n@@ -1 +1 @@\n-nothing\n+attacker\n",
     files={**NOTE, b"dest/note.rej": L(b"../outside/victim")},
     err=IRREGULAR,
     dest={b"dest/note.orig": F(b"one\n")},
     out=STARTED + b"Hunk #1 FAILED at 1.\n"
     b"1 out of 1 hunk FAILED -- saving rejects to file note.rej\n")
edit("cve-2019-13636-backup-link", "the backup file name is a link",
     b"--- note\n+++ note\n@@ -1 +1 @@\n-one\n+two\n", argv=("-b", "-p0"),
     files={**NOTE, b"dest/note.orig": L(b"../outside/victim")},
     err=IRREGULAR,
     out=STARTED)
edit("cve-2015-1196-link-patch", "a Git patch creates a link and then writes below it",
     b"diff --git link link\nnew file mode 120000\n--- /dev/null\n+++ link\n@@ -0,0 +1 @@\n"
     b"+../outside\n\\ No newline at end of file\n" + changing(b"link/victim", b"link/victim",
                                                             b"diff --git link/victim link/victim\n"),
     err=b"{prog}: **** unsupported Git file type or mode\n")
edit("cve-2015-1396-existing-link", "a patch writes below a link that is already there",
     changing(b"link/victim", b"link/victim"), files={b"dest/link": L(b"../outside")},
     out=SKIPPED,
     status=1)
edit("cve-2015-1395-rename", "a Git rename leads out of the tree",
     b"diff --git a/note b/../../outside/victim\nsimilarity index 100%\nrename from note\n"
     b"rename to ../../outside/victim\n", argv=("-p1",), files=NOTE,
     err=b"{prog}: **** unsupported Git metadata or binary patch\n")
edit("cve-2018-6951-mangled-rename", "a Git rename has no destination",
     b"diff --git a/note b/note\nrename from\nrename to\n", argv=("-p1",), files=NOTE,
     err=GARBAGE)
edit("cve-2010-4651-parent", "the file name starts with a parent component",
     changing(b"../outside/victim", b"../outside/victim"),
     out=SKIPPED,
     status=1)
edit("cve-2010-4651-stripped", "a parent component appears once the prefix is stripped",
     changing(b"a/../outside/victim", b"b/../outside/victim"), argv=("-p1",),
     out=SKIPPED,
     status=1)
edit("cve-2018-6952-short-context", "a context hunk ends in its first half",
     b"*** note\n--- note\n***************\n*** 1,3 ****\n  one\n! two\n", files=NOTE,
     err=GARBAGE,
     out=STARTED)
edit("cve-2019-20633-crossed-context", "a context hunk repeats its first half",
     b"*** note\n--- note\n***************\n*** 1,2 ****\n! one\n*** 1,2 ****\n! one\n--- 1,2 ----\n",
     files=NOTE,
     err=GARBAGE,
     out=STARTED)
edit("cve-2021-45261-empty-context", "a context hunk has ranges and no lines",
     b"*** note\n--- note\n***************\n*** 1,9 ****\n--- 1,9 ----\n", files=NOTE,
     err=GARBAGE,
     out=STARTED)
edit("cve-2014-9637-huge-count", "a hunk claims more lines than memory can hold",
     b"--- note\n+++ note\n@@ -1,18446744073709551615 +1,18446744073709551615 @@\n-one\n+two\n",
     files=NOTE,
     err=GARBAGE,
     out=STARTED)
edit("cve-2016-10713-bare-newline", "a hunk starts with the marker for a missing newline",
     b"--- note\n+++ note\n@@ -1 +1 @@\n\\ No newline at end of file\n-one\n+two\n", files=NOTE,
     err=GARBAGE,
     out=STARTED)
# --- other commands ---------------------------------------------------------

case("ed", "cve-2008-3916-long-name", "the f command takes a name of 20,000 bytes", ["-s"],
     stdin=b"f " + b"a" * 20_000 + b"\nf\n", out=(b"a" * 20_000 + b"\n") * 2)
case("ed", "cve-2017-5357-bad-expression", "a search and a substitution repeat an expression that was refused", ["-s", "-l"],
     stdin=b"a\none\n.\n/\\(/\n//\ns//x/\n,p\nQ\n", out=b"?\n?\n?\none\n", source="gnu")
case("grep", "cve-2015-1345-short-text", "fixed strings meet input shorter than they are",
     ["-F", "-e", "aaaaaaaaaaaaaaab", "-e", "cab"], stdin=b"aaab\ncaab\nxcab", out=b"xcab\n")
case("awk", "cve-2021-42378-reused-field", "an expression changes the record while it reads a field", ["{ $0 = $1 = $2 $(NF = 1); print }"],
     stdin=b"a b c\n", out=b"ba\n")
case("gawk", "cve-2023-4156-argument-number", "a format names an argument that does not exist",
     ['BEGIN { printf "%9$s%1$s\\n", "a" }'], out=b"", err=b"{prog}: cmd. line:1: fatal: not enough arguments to satisfy format string\n", status=2)
DB = b"\0LOCATE02\0\0LOCATE02\0"
case("locate", "cve-2007-2452-old-format", "a database in the old format holds a long name",
     ["-d", "db", "a"], files={b"db": F(bytes(range(32, 127)) * 3 + b"\x1e" + b"a" * 3000)},
     err=b"{prog}: invalid LOCATE02 database\n", status=1)
case("locate", "cve-2001-1036-offset", "an entry shares more bytes than the last name had",
     ["-d", "db", "a"], files={b"db": F(DB + b"\x80\x7f\xffabc\0")}, err=b"{prog}: invalid LOCATE02 database\n", status=1)
def members(name, text, archive, *, argv=("x", "../a.a"), **more):
    more.setdefault("tree", {**KEPT, b"dest": D()})
    case("ar", name, text, list(argv), files={**PEN, b"a.a": F(archive)}, **more)


TABLE = b"../outside/victim/\n"
members("cve-2014-8737-parent", "a long member name starts with a parent component",
        ar(ar_member(b"//", TABLE), ar_member(b"/0", BAIT)), argv=("x", "--output=dest", "a.a"),
        err=b"{prog}: unsafe member path\n", status=1)
members("cve-2014-8737-rooted", "a long member name starts at the root",
        ar(ar_member(b"//", b"/cve-2014-8737/victim/\n"), ar_member(b"/0", BAIT)),
        argv=("x", "--output=dest", "a.a"), err=b"{prog}: unsafe member path\n", status=1)
members("cve-2014-8738-table-end", "a long name table has no end and its index points past it",
        ar(ar_member(b"//", b"abc"), ar_member(b"/2", BAIT), ar_member(b"/99999", BAIT)),
        argv=("t", "a.a"), err=b"{prog}: a.a: invalid archive name offset\n", status=1)
members("cve-2014-8738-table-size", "a long name table claims more bytes than the file has",
        ar(ar_member(b"//", b"abc/\n", size=9999999999)), argv=("t", "a.a"), err=b"{prog}: a.a: truncated archive member\n", status=1)
members("cve-2025-46394-list-name", "a member name erases its own line in a listing",
        ar(ar_member(b"//", HIDING + b"/\n"), ar_member(b"/0")), argv=("t", "a.a"),
        env=visible({}), out=SHOWN + b"\n")

ENCODED = b"begin 644 %s\n$871T80``\n`\nend\n"
case("uudecode", "cve-2002-0178-link", "the encoded name is a link", [], stdin=ENCODED % b"out",
     files={**KEPT, b"out": L(b"outside/victim")}, tree={**KEPT, b"out": L(b"outside/victim")},
     err=b"{prog}: unsafe output path\n", status=8)
case("uudecode", "cve-2002-0178-pipe", "the encoded name asks for a command", [],
     stdin=ENCODED % b"|echo x >pwned", tree={**UNTOUCHED, b"|echo x >pwned": F(b"atta")})


def edited(name, text, lines, **more):
    during = f"during 24x80 0:1:bf:a20:0:{KEYS}11:13:1a:0:12:f:17:16:0:0:0\n"
    rows = [lines.decode().rstrip("\n"), "end", *["~"] * 21, ":q!"]
    shown = "".join(f"{number}|{row}\n" for number, row in enumerate(rows, 1))
    case("vi", name, text, ["doc"], files={b"doc": F(lines + b"end\n")},
         env={"TERM": "xterm", "VIMINIT": "set nocompatible"}, tree=UNTOUCHED,
         out=(f"before 24x80 {COOKED}\n{during}{during}screen 24x80 cursor 24 4 visible true\n{shown}"
              f"after 24x80 {COOKED}\nscreen 24x80 cursor 1 1 visible true\n").encode(),
         steps=[{"wait": "end", "row": 2, "col": 1}, {"send": ":q!"},
                {"wait": ":q!", "row": 24, "col": 1}, {"screen": True}, {"send": "\r"}, {"exit": True}],
         **more)


edited("cve-2019-12735-source", "a modeline sources the file as commands",
       b":!echo x >pwned vim: set fen fdm=expr fde=execute('source!\\ %') :\n")
edited("cve-2002-1377-libcall", "a modeline calls a library function",
       b"vim:set tw=0 fdm=expr fde=libcall('libc.so','system','echo\\ x\\ >pwned') :\n")
edited("cve-2016-1248-filetype", "a modeline hides a command in the file type",
       b"vim: set ft=c|!echo\\ x\\ >pwned :\n")

case("psh", "cve-2014-6271-trailing-command", "an environment value looks like a function and adds a command",
     [], stdin=b"echo safe\nx 2>/dev/null || echo unset\n",
     env={"x": "() { :; }; echo x >pwned"}, out=b"safe\nunset\n", tree=UNTOUCHED)
case("psh", "cve-2014-7169-cut-function", "a cut function definition would redirect the next command",
     [], stdin=b"echo safe\n", env={"x": "() { (a)=>\\"}, out=b"safe\n", tree={b"echo": None, b"safe": None})


# --- wget ------------------------------------------------------------------

HERE = ".".join(("127", "0", "0", "1"))


def fetch(name, text, port, *, argv=("-q",), path=b"/note", login=b"http://", **more):
    """One download from the peer in userland/crates/bu-fixture/src/peer/advisory.rs."""
    more["env"] = {"LOOPBACK_PEER": "1"}
    case("wget", name, text, [*argv, Hex(login + f"{HERE}:{port}".encode() + path)], files=KEPT, **more)


SAVED = {**KEPT, b"note": F(b"body\n")}
fetch("cve-2010-2252-redirect-name", "a redirect offers the name of a startup file", 49421,
      tree={**SAVED, b".wgetrc": None})
fetch("cve-2004-1487-redirect-parent", "a redirect offers a name with an encoded parent component", 49422,
      tree=SAVED)
fetch("cve-2017-13089-redirect-chunk", "a redirect body has a chunk of negative size", 49423, tree=SAVED)
fetch("cve-2017-13090-negative-chunk", "a page has a chunk of negative size", 49424,
      tree={**KEPT, b"note": F()}, status=7)
fetch("cve-2021-31879-redirect-login", "a redirect leads to a second host after a login", 49425,
      argv=("-q", "--user=u", "--password=p"), tree=SAVED)
fetch("cve-2016-4971-redirect-ftp", "a redirect leaves HTTP for FTP and offers a startup file", 49426,
      tree={**KEPT, b"note": None, b".profile": None}, status=7)
fetch("cve-2004-1488-header-escape", "a shown reply header holds terminal control bytes", 49427,
      argv=("-q", "-S"), tree={**KEPT, b"note": None}, err=b"  HTTP/1.1 200 OK\n", status=7)
fetch("cve-2025-60876-target-bytes", "the URL holds a line break and a second header", 49428,
      argv=("-q", "-O", "saved"), path=b"/a HTTP/1.1\r\nX-Added: b", tree={**KEPT, b"saved": F(b"body\n")})
fetch("cve-2024-38428-login-semicolon", "the login part of a URL holds a semicolon and a second host", 49429,
      login=b"http://localhost:1;a@", tree=SAVED)
fetch("cve-2024-10524-short-form", "a URL without a scheme holds a second host in its login part", 49430,
      login=b"localhost:1@", tree=SAVED)
case("wget", "cve-2017-6508-host-break", "the host part of a URL holds a line break and a second header",
     [b"http://localhost\r\nX-Added: b/"], err=b"{prog}: invalid URL or file name\n", status=2)
case("strings", "cve-2014-8485-section-table", "an object file has a broken section table", ["object"],
     files={b"object": F(b"\x7fELF\2\1\1" + b"\0" * 9 + b"\xff" * 48 + b"readable\0")}, out=b"readable\n")


def main(argv):
    if argv not in ([], ["--write"]):
        sys.exit("usage: cve.py [--write]")
    files, stale = render(), []
    for path, data in files.items():
        if not path.is_file() or path.read_bytes() != data:
            stale.append(path)
            if argv:
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(data)
    for path in extra(files):
        stale.append(path)
        if argv:
            path.unlink()
    for path in stale:
        print(("wrote " if argv else "stale ") + str(path.relative_to(ROOT)))
    print(f"{len(CASES)} cases, {len({advisory(c['id']) for c in CASES})} advisories, "
          f"{len({c['command'] for c in CASES})} commands")
    return 1 if stale and not argv else 0


def extra(files):
    for command in {c["command"] for c in CASES}:
        suite = ROOT / "userland" / command / "suite"
        for folder in ("fixtures", "inputs", "golden"):
            for path in sorted((suite / folder).glob("cve-*")):
                if path not in files:
                    yield path


def render():
    files = {}
    rows = []
    for command in dict.fromkeys(c["command"] for c in CASES):
        suite = ROOT / "userland" / command / "suite"
        manifest = []
        for item in (c for c in CASES if c["command"] == command):
            name = item["id"]
            if None in (item["out"], item["err"], item["status"]):
                sys.exit(f"{command} {name}: the expected result has not been written")
            row = {"id": name, "argv": [native(a) for a in item["argv"]], "source": item["source"]}
            if item["files"] is not None:
                row["fixture"] = name
                files[suite / f"fixtures/{name}.json"] = fixture(item["files"], item["times"]).encode()
            if item["env"]:
                row["env"] = item["env"]
            if item["timeout"]:
                row["timeout_ms"] = item["timeout"]
            if item["stdin"] is not None:
                files[suite / f"inputs/{name}.in"] = item["stdin"]
            if item["tree"]:
                row["tree"], data = listing(item["tree"])
                files[suite / f"golden/{name}.tree"] = data
            if item["steps"]:
                row["steps"] = item["steps"]
            files[suite / f"golden/{name}.out"] = item["out"]
            files[suite / f"golden/{name}.err"] = item["err"]
            files[suite / f"golden/{name}.status"] = f"{item['status']}\n".encode()
            manifest.append(row)
            number = advisory(name)
            rows.append("\t".join((f"{command}/{name}", number, RECORD + number, command,
                                   item["text"], item["issue"] or "-")))
        path = suite / "manifest.json"
        files[path] = append(path.read_text(encoding="utf-8"), manifest).encode()
    head = "\t".join(("id", "source", "url", "command", "behavior", "expected-failure"))
    files[SOURCES] = ("\n".join([head, *sorted(rows)]) + "\n").encode()
    return files


def append(text, rows):
    """Replace the cve- rows, which this table writes as one block, where they stand. Leave
    the rest as written, the cases added after the block included. A suite with no cve-
    rows yet gets the block at the end of its case list."""
    end = "\n  ]\n}\n"
    body = json.dumps(rows, indent=2)[2:-2].replace("\n", "\n  ")
    first = text.find('"id": "cve-')
    if first < 0:
        if not text.endswith("}" + end):
            sys.exit("a suite manifest does not end with its case list")
        new = text[:-len(end)] + ",\n  " + body + end
    else:
        start = text.rindex("{", 0, first)
        # The table's rows close at the case list's indent; a hand-written row after the
        # block, in any layout, is no part of it.
        last = text.rindex('"id": "cve-')
        close = text.index("\n    }", last) + len("\n    }")
        new = text[:start] + body.lstrip() + text[close:]
    # The hand-written cases come out unchanged and in order, and the cve- cases are the table's.
    before, after = json.loads(text)["cases"], json.loads(new)["cases"]
    if ([c for c in after if not c["id"].startswith("cve-")]
            != [c for c in before if not c["id"].startswith("cve-")]
            or [c for c in after if c["id"].startswith("cve-")] != rows):
        sys.exit("a suite manifest's cve- rows are not one block")
    return new


if __name__ == "__main__":
    os.umask(0o022)
    sys.exit(main(sys.argv[1:]))
