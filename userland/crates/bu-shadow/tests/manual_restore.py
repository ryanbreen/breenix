"""Run the manual restore in Breenix's accounts guide as an administrator would.

Takes the directory of standalone binaries, with cp, pwck, and grpck. The shell
blocks come from the document: the first saves and rehearses, and the second
changes the live files. The guide is Breenix's docs/users/accounts.md; this
crate's tests/data/accounts.md is the copy Breenix's import guard holds equal to it.
"""
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

bins = Path(sys.argv[1]).resolve()
guide = Path(__file__).resolve().parent / "data/accounts.md"
blocks = re.findall(r"^```sh\n(.*?)^```$", guide.read_text(encoding="utf-8"), re.M | re.S)
blocks = [b for b in blocks if "original-" in b]
assert len(blocks) == 2, f"{len(blocks)} restore blocks in {guide.name}"
REHEARSE, RESTORE = blocks

# In the order of the journal. A pending vigr adds bob to wheel.
OLD = {
    "shadow": b"ann:!:1::::::\nbob:!:1::::::\n",
    "gshadow": b"staff:!::\nwheel:!::\n",
    "group": b"staff:x:10:\nwheel:x:12:\n",
    "passwd": b"ann:x:1:10::/:/bin/sh\nbob:x:2:10::/:/bin/sh\n",
}
NEW = {"gshadow": b"staff:!::\nwheel:!::bob\n", "group": b"staff:x:10:\nwheel:x:12:bob\n"}


def contents(directory):
    return {p.relative_to(directory): p.read_bytes()
            for p in directory.rglob("*") if p.is_file() and p.name != ".pwd.lock"}


def lay_out(root):
    """The journal of a writer that died after it had replaced gshadow."""
    etc = root / "etc"
    etc.mkdir(parents=True, mode=0o755)
    private = etc / ".account-edit-4215"
    private.mkdir(mode=0o700)

    def put(path, data, mode=0o600):
        path.write_bytes(data)
        path.chmod(mode)

    listing = b""
    for name, data in OLD.items():
        put(etc / name, data, 0o600 if "shadow" in name else 0o644)
        for kind, saved in (("original", data), ("replacement", NEW.get(name))):
            if saved is not None:
                put(private / f"{kind}-{name}", saved)
                listing += f"{kind}-{name} {len(saved)}\n".encode()
    put(etc / "gshadow", NEW["gshadow"])
    put(private / "publishing", listing)
    put(private / "pid", b"4215\n")
    for name in OLD:
        os.link(private / "pid", etc / f"{name}.lock")
    return etc, private


def run(block, root, keep):
    # The document sets the two names for the live system.
    block = re.sub(r"^(root|keep)=.*\n", "", block, flags=re.M)
    env = dict(os.environ, root=str(root), keep=str(keep),
               PATH=f"{bins}:{os.environ['PATH']}")
    return subprocess.run(["sh", "-c", block], env=env, capture_output=True, check=False)


def cut_short(etc, private):
    (private / "original-shadow").write_bytes(OLD["shadow"].splitlines(True)[0])


def no_state(etc, private):
    (private / "publishing").unlink()


def changed(etc, private):
    (etc / "group").write_bytes(b"staff:x:10:\nhand:x:13:\n")


with tempfile.TemporaryDirectory(dir=".") as temp:
    for damage, usable in ((cut_short, False), (no_state, False), (changed, True)):
        root = Path(temp).resolve() / damage.__name__
        keep = root.with_name(damage.__name__ + "-keep")
        etc, private = lay_out(root)
        damage(etc, private)
        before = contents(etc)
        refused = subprocess.run([bins / "pwck", "-r", "-q", "--root", root],
                                 capture_output=True, check=False)
        assert refused.returncode and os.fsencode(private) in refused.stderr, refused

        done = run(REHEARSE, root, keep)
        assert (done.returncode == 0) == usable, (damage.__name__, done)
        # Whatever the rehearsal says, the live files and a whole copy remain.
        assert contents(etc) == before, damage.__name__
        assert contents(keep / "saved/etc") == before, damage.__name__
        if usable:
            done = run(RESTORE, root, keep)
            assert done.returncode == 0, done
            assert contents(etc) == {Path(k): v for k, v in OLD.items()}, contents(etc)
            assert contents(keep / "saved/etc") == before
