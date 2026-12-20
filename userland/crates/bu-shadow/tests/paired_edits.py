"""Paired vipw and vigr edits. Takes the directory of standalone binaries.

The editor copies a prepared file over its argument, and each answer arrives
on standard input.
"""
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile

# A background shell job starts with SIGINT ignored, and its children inherit that.
signal.signal(signal.SIGINT, signal.default_int_handler)
bins = Path(sys.argv[1]).resolve()
BASE = {
    "passwd": b"a:x:1000:1000:A\xff:/home/a:/bin/sh\nb:x:1001:1000::/:/bin/sh\n",
    "shadow": b"a:!:1:0:99999:7:::\nb:!:1:0:99999:7:::\n",
    "group": b"staff:x:1000:\nwheel:x:10:b\nusers:x:100:a\n",
    "gshadow": b"staff:!::\nwheel:!:a:b\nusers:!::a\n",
}
PAIRS = {"vipw": ("passwd", "shadow"), "vigr": ("group", "gshadow")}
EDITS = {
    "vipw": {
        "add": (BASE["passwd"] + b"c:x:1002:1000:\xe9:/:/bin/sh\n",
                BASE["shadow"] + b"c:!:1:0:99999:7:::\n"),
        "delete": (BASE["passwd"].splitlines(True)[0], BASE["shadow"].splitlines(True)[0]),
        "rename": (BASE["passwd"].replace(b"b:x", b"next:x"),
                   BASE["shadow"].replace(b"b:!", b"next:!")),
    },
    "vigr": {
        "add": (BASE["group"] + b"extra:x:1002:a\n", BASE["gshadow"] + b"extra:!::a\n"),
        "delete": (BASE["group"].replace(b"wheel:x:10:b\n", b""),
                   BASE["gshadow"].replace(b"wheel:!:a:b\n", b"")),
        "rename": (BASE["group"].replace(b"wheel", b"next"),
                   BASE["gshadow"].replace(b"wheel", b"next")),
    },
}
# The one-sided entry that each half of an edit leaves.
ALONE = {"vipw": {"add": b"c", "delete": b"b", "rename": b"next"},
         "vigr": {"add": b"extra", "delete": b"wheel", "rename": b"next"}}


class Tree:
    def __init__(self, temp, missing=()):
        self.root = Path(temp).resolve() / f"tree-{len(list(Path(temp).iterdir()))}"
        self.etc = self.root / "etc"
        self.etc.mkdir(parents=True, mode=0o755)
        self.root.chmod(0o755)
        self.start = {k: v for k, v in BASE.items() if k not in missing}
        for name, data in self.start.items():
            path = self.etc / name
            path.write_bytes(data)
            path.chmod(0o600 if "shadow" in name else 0o644)
        self.editor = self.root / "editor"
        self.script('cp "$NEW/$1" "$1"')

    def script(self, text):
        self.editor.write_text("#!/bin/sh\n" + text + "\n")
        self.editor.chmod(0o700)

    def new(self, **files):
        for name, data in files.items():
            (self.root / name).write_bytes(data)

    def popen(self, tool, *args):
        env = dict(os.environ, VISUAL=str(self.editor), NEW=str(self.root))
        pipe = subprocess.PIPE
        return subprocess.Popen([bins / tool, "--root", self.root, *args],
                                env=env, stdin=pipe, stdout=pipe, stderr=pipe)

    def run(self, tool, *args, answers=b""):
        child = self.popen(tool, *args)
        out, err = child.communicate(answers, timeout=30)
        assert child.returncode >= 0 and not out, (child.returncode, out, err)
        return child.returncode, err

    def check(self, **changed):
        want = dict(self.start, **changed)
        for name, data in want.items():
            assert (self.etc / name).read_bytes() == data, (name, (self.etc / name).read_bytes())
            mode = (self.etc / name).stat().st_mode & 0o777
            assert mode == (0o600 if "shadow" in name else 0o644), (name, oct(mode))
        # No lock, private directory, or staged file survives.
        assert sorted(p.name for p in self.etc.iterdir()) == sorted([".pwd.lock", *want])


def published(temp):
    """Add, delete, and rename on both pairs, whichever file comes first."""
    for tool, (public, secret) in PAIRS.items():
        for edit, (first, second) in EDITS[tool].items():
            for flags in ([], ["-s"], ["-q"]):
                tree = Tree(temp)
                tree.new(**{public: first, secret: second})
                status, err = tree.run(tool, *flags, answers=b"y\n")
                assert status == 0, (tool, edit, flags, err)
                tree.check(**{public: first, secret: second})
                # b was in wheel. Its membership is named, not dropped.
                stale = tool == "vipw" and edit != "add"
                assert (b"'wheel'" in err and b"'b'" in err) == stale, (tool, edit, err)


def reported(temp):
    """An edit of one file names the entry that the other file lacks."""
    for tool, (public, secret) in PAIRS.items():
        for edit, both in EDITS[tool].items():
            for flags, name, data in (([], public, both[0]), (["-s"], secret, both[1])):
                for answers in (b"", b"n\n"):
                    tree = Tree(temp)
                    tree.new(**{name: data})
                    status, err = tree.run(tool, *flags, answers=answers)
                    quoted = b"'" + ALONE[tool][edit] + b"'"
                    assert status == 1 and quoted in err, (tool, edit, flags, err)
                    assert public.encode() in err and secret.encode() in err, err
                    tree.check()


def other_edits(temp):
    # A change that keeps the pair matched needs no answer.
    tree = Tree(temp)
    passwd = BASE["passwd"].replace(b"A\xff", b"B\xfe")
    tree.new(passwd=passwd)
    assert tree.run("vipw")[0] == 0
    tree.check(passwd=passwd)
    # Quiet asks only about a pair that does not match.
    tree = Tree(temp)
    tree.new(passwd=passwd)
    assert tree.run("vipw", "-q") == (0, b"")

    # Members follow the edited file, and a new one needs an account.
    tree = Tree(temp)
    tree.new(group=BASE["group"].replace(b"staff:x:1000:", b"staff:x:1000:a"))
    assert tree.run("vigr")[0] == 0
    tree.check(group=BASE["group"].replace(b"staff:x:1000:", b"staff:x:1000:a"),
               gshadow=BASE["gshadow"].replace(b"staff:!::", b"staff:!::a"))
    tree = Tree(temp)
    tree.new(group=BASE["group"].replace(b"staff:x:1000:", b"staff:x:1000:absent"))
    status, err = tree.run("vigr")
    assert status == 1 and b"'absent'" in err, err
    tree.check()
    # Two files that both list members must agree.
    tree = Tree(temp)
    tree.new(group=BASE["group"].replace(b"wheel:x:10:", b"wheel:x:11:"),
             gshadow=BASE["gshadow"].replace(b"users:!::a", b"users:!::b"))
    status, err = tree.run("vigr", answers=b"y\n")
    assert status == 1 and b"'users'" in err, err
    tree.check()

    # A primary group stays while an account needs it.
    tree = Tree(temp)
    tree.new(group=BASE["group"].replace(b"staff:x:1000:\n", b""),
             gshadow=BASE["gshadow"].replace(b"staff:!::\n", b""))
    status, err = tree.run("vigr", answers=b"y\n")
    assert status == 1 and b"'a'" in err and b"1000" in err, err
    tree.check()

    # Without gshadow, group has no pair. The first -s creates one.
    tree = Tree(temp, missing=["gshadow"])
    tree.new(group=EDITS["vigr"]["add"][0])
    assert tree.run("vigr") == (0, b"")
    tree.check(group=EDITS["vigr"]["add"][0])
    tree = Tree(temp, missing=["gshadow"])
    group, gshadow = EDITS["vigr"]["rename"]
    tree.new(group=group, gshadow=gshadow)
    assert tree.run("vigr", "-s", answers=b"y\n")[0] == 0
    tree.check(group=group, gshadow=gshadow)

    # A refused pair keeps its drafts for another attempt.
    tree = Tree(temp)
    passwd, shadow = EDITS["vipw"]["add"]
    tree.new(passwd=passwd, shadow=b"c:bad\n")
    tree.new(**{"shadow.next": shadow})
    # The second visit leaves passwd as it finds it.
    tree.script('[ "$1" = passwd ] && [ -e "$NEW/seen" ] && exit 0\n'
                'cp "$NEW/$1" "$1"; : > "$NEW/seen"\n'
                '[ "$1" != shadow ] || cp "$NEW/shadow.next" "$NEW/shadow"')
    status, err = tree.run("vipw", answers=b"y\ny\n")
    assert status == 0 and b"shadow entry on line 1" in err, err
    tree.check(passwd=passwd, shadow=shadow)


def swept(temp):
    """A writer removes the empty directory that a finished one had to leave.

    The holder of the record lock does not care whose process ID is in its name.
    """
    tree = Tree(temp)
    done = subprocess.Popen([sys.executable, "-c", "pass"])
    done.wait()
    live = tree.etc / f".account-edit-{os.getpid()}"
    for path in (tree.etc / f".account-edit-{done.pid}", live):
        path.mkdir(mode=0o700)
    passwd = BASE["passwd"].replace(b"/home/a", b"/home/b")
    tree.new(passwd=passwd)
    assert tree.run("vipw")[0] == 0
    tree.check(passwd=passwd)


def signalled(temp):
    """End the command at each step of a delete. Both files stay whole."""
    ask = b"[y/N] "
    for tool, (public, secret) in PAIRS.items():
        first, second = EDITS[tool]["delete"]
        for number in (signal.SIGKILL, signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
            for step in ("first editor", "pair question", "second editor", "retry question"):
                tree = Tree(temp)
                tree.new(**{public: first, secret: b"bad\n" if "retry" in step else second})
                stop = {"first editor": public, "second editor": secret}.get(step, "none")
                # The copy is complete when the editor announces itself.
                tree.script(f'cp "$NEW/$1" "$1"\n[ "$1" != {stop} ] || {{ echo ready; read end; }}')
                child = tree.popen(tool)
                if step != "first editor":
                    question(child.stderr, ask)
                    if step != "pair question":
                        child.stdin.write(b"y\n")
                        child.stdin.flush()
                if "editor" in step:
                    assert child.stdout.readline() == b"ready\n"
                elif "retry" in step:
                    question(child.stderr, ask)
                child.send_signal(number)
                # The cleaner holds the output pipes until it has finished.
                child.communicate(timeout=30)
                assert child.returncode == -number, (tool, number, step, child.returncode)
                tree.check()


def question(stream, text):
    seen = b""
    while not seen.endswith(text):
        byte = stream.read(1)
        assert byte, seen
        seen += byte


failures = []
for case in (published, reported, other_edits, swept, signalled):
    with tempfile.TemporaryDirectory(dir=".") as directory:
        try:
            case(directory)
            print(f"ok {case.__name__}")
        except AssertionError as error:
            failures.append(case.__name__)
            print(f"FAIL {case.__name__}: {error}")
sys.exit(bool(failures))
