"""Drive the session programs on pseudoterminals, as root, in a container.

The first argument is a directory of Linux builds: login, su, runuser, agetty,
sulogin, vlock, chpasswd, deluser, addgroup, and delgroup. The test replaces
/etc/passwd, so it runs only where /.dockerenv exists. The container needs the
SYS_TTY_CONFIG and SYS_RESOURCE capabilities (vhangup, and raising a limit).
"""
import fcntl
import os
from pathlib import Path
import pty
import re
import resource
import select
import shutil
import signal
import struct
import subprocess
import sys
import termios
import time
import traceback

BINS = Path(sys.argv[1]).resolve()
if not Path("/.dockerenv").exists():
    sys.exit("run this in a container: it replaces the account files")
GOOD, ROOT_PW, NEW = b"first-secret", b"root-secret", b"second-secret"
RECORD = 400 if os.uname().machine == "aarch64" else 384


def put(path, text, mode=0o644):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(text.encode() if isinstance(text, str) else text)
    os.chown(path, 0, 0)
    path.chmod(mode)


def reset():
    put("/etc/passwd", "root:x:0:0::/root:/bin/sh\nua:x:2001:2001::/home/ua:/bin/sh\n"
        "ub:x:2002:2002::/home/ub:/bin/sh\nold:x:2003:2001::/:/bin/sh\n"
        "svc:x:101:2001::/:/sbin/nologin\n")
    put("/etc/shadow", "".join(f"{n}:!:20000:0:99999:7:::\n" for n in ("root", "ua", "ub", "old", "svc")), 0o600)
    put("/etc/group", "root:x:0:\ntty:x:5:\nwheel:x:10:ub\nua:x:2001:\nub:x:2002:\nextra:x:2100:ua\n")
    Path("/etc/gshadow").unlink(missing_ok=True)
    put("/etc/shells", "/bin/sh\n/bin/ash\n")
    put("/etc/login.defs", "FAIL_DELAY 1\nLOGIN_RETRIES 1\nUMASK 027\nROOT_LOGIN no\n")
    for name in ("utmp", "wtmp", "btmp", "lastlog"):
        for where in ("/run", "/var/log"):
            Path(where, name).unlink(missing_ok=True)
    put("/var/log/auth.log", "", 0o640)
    put("/dev/kmsg", "")
    Path("/etc/motd").unlink(missing_ok=True)
    for name, uid in (("ua", 2001), ("ub", 2002)):
        home = Path("/home", name)
        home.mkdir(parents=True, exist_ok=True)
        os.chown(home, uid, uid)
    pairs = b"".join(b"%s:%s\n" % p for p in ((b"root", ROOT_PW), (b"ua", GOOD), (b"ub", GOOD), (b"old", GOOD)))
    subprocess.run([BINS / "chpasswd"], input=pairs, check=True)


def shadow(name, field, value):
    rows = [row.split(":") for row in Path("/etc/shadow").read_text().splitlines()]
    for row in rows:
        if row[0] == name:
            row[field] = value
    put("/etc/shadow", "".join(":".join(row) + "\n" for row in rows), 0o600)


class Terminal:
    """A program on a new pseudoterminal, in a session of its own."""

    def __init__(self, *argv, uid=0, env=None, limit=None, attach=True):
        self.master, slave = pty.openpty()
        self.slave = os.ttyname(slave)
        self.seen = b""
        self.at = 0
        groups = {2001: [2001, 2100], 2002: [2002, 10]}.get(uid, [0])

        def setup():
            os.setsid()
            if attach:
                fcntl.ioctl(0, termios.TIOCSCTTY, 0)
            if limit is not None:
                resource.setrlimit(resource.RLIMIT_FSIZE, (limit, limit))
            if uid:
                os.setgroups(groups)
                os.setresgid(uid, uid, uid)
                os.setresuid(uid, uid, uid)

        if uid:
            os.fchown(slave, uid, 5)
        argv = [a.replace("@line", self.slave.removeprefix("/dev/")) if isinstance(a, str) else a for a in argv]
        environment = {"PATH": "/bin:/usr/bin", "TERM": "xterm", **(env or {})}
        stdio = slave if attach else subprocess.DEVNULL
        self.child = subprocess.Popen(argv, stdin=stdio, stdout=stdio, stderr=stdio,
                                      preexec_fn=setup, env=environment, cwd="/")
        # Keep the slave open, so its modes can be read after the program ends.
        self.hold = slave if attach else os.close(slave)

    def pump(self, seconds):
        if not select.select([self.master], [], [], seconds)[0]:
            return False
        try:
            data = os.read(self.master, 4096)
        except OSError:
            # A hung-up line is between two opens, or is closed.
            time.sleep(0.01)
            return False
        self.seen += data
        return True

    def expect(self, text, seconds=20):
        end = time.monotonic() + seconds
        while text not in self.seen[self.at:]:
            assert time.monotonic() < end, (text, self.seen)
            self.pump(0.2)
        self.at = self.seen.index(text, self.at) + len(text)
        return self

    def send(self, text):
        os.write(self.master, text)
        return self

    def password(self, text=GOOD, prompt=b"assword: "):
        return self.expect(prompt).send(text + b"\n")

    def echo(self):
        return bool(termios.tcgetattr(self.hold)[3] & termios.ECHO)

    def end(self, status=None):
        deadline = time.monotonic() + 20
        while self.child.poll() is None:
            assert time.monotonic() < deadline, self.seen
            self.pump(0.05)
        while self.pump(0):
            pass
        for fd in (self.master, self.hold):
            if fd is not None:
                os.close(fd)
        assert status is None or self.child.returncode == status, (self.child.returncode, self.seen)
        return self.seen


def records(path):
    data = Path(path).read_bytes() if Path(path).exists() else b""
    assert len(data) % RECORD == 0
    out = []
    for i in range(0, len(data), RECORD):
        kind, _, pid, line, _, user = struct.unpack("<hhi32s4s32s", data[i:i + 76])
        out.append((kind, line.rstrip(b"\0").decode(), user.rstrip(b"\0").decode()))
    return out


def log():
    return Path("/var/log/auth.log").read_text()


def install():
    put("/etc/profile", "")
    # Off Breenix the account store expects files of the effective group, so
    # su is also set-group-ID here. Breenix installs it as mode 4755.
    for name, mode in (("su", 0o6755), ("login", 0o755), ("true", 0o755)):
        if (BINS / name).exists():
            Path("/bin", name).unlink(missing_ok=True)
            shutil.copy(BINS / name, f"/bin/{name}")
            os.chmod(f"/bin/{name}", mode)


PROBE = "id -u; id -g; id -G; echo H=$HOME S=$SHELL U=$USER P=$PATH T=$TERM X=$X; umask; pwd; echo end-$0"


def test_login():
    put("/etc/motd", "message of the day\n")
    t = Terminal("/bin/login", "ua", env={"X": "leak", "LD_PRELOAD": "/x"})
    t.password().expect(b"message of the day")
    line = t.slave.removeprefix("/dev/")
    stat = os.stat(t.slave)
    assert (stat.st_uid, stat.st_gid, stat.st_mode & 0o777) == (2001, 5, 0o620)
    t.send(PROBE.encode() + b"\n").expect(b"end--sh").send(b"exit\n")
    seen = t.end(0).replace(b"\r", b"")
    assert b"\n2001\n2001\n2001 2100\n" in seen, seen
    assert b"H=/home/ua S=/bin/sh U=ua P=/usr/bin:/bin:/usr/local/bin T=xterm X=\n" in seen, seen
    assert b"\n0027\n/home/ua\n" in seen and GOOD not in seen, seen
    assert records("/run/utmp") == [(7, line, "ua")] and records("/var/log/wtmp") == [(7, line, "ua")]
    assert os.stat("/var/log/wtmp").st_mode & 0o777 == 0o644
    t = Terminal("/bin/login", "2001").password().expect(b"Last login: ").expect(f" on {line}".encode())
    t.send(b"exit\n").end(0)
    put("/home/ua/.hushlogin", "")
    t = Terminal("/bin/login", "ua").password().send(b"exit\n")
    assert b"Last login" not in t.end(0)


def test_login_refusals():
    """Every refusal looks the same, is recorded, and starts nothing."""
    shadow("ub", 7, "1")
    shadow("old", 1, "!")
    answers = set()
    for name, secret, why, shown in (
        ("ua", b"wrong", "password", "ua"), ("ub", GOOD, "account-expired", "ub"),
        ("old", GOOD, "password", "old"), ("svc", GOOD, "password", "svc"),
        ("root", ROOT_PW, "root-login", "root"), ("nobody-here", GOOD, "unknown-or-malformed-account", "UNKNOWN"),
    ):
        start = time.monotonic()
        answers.add(Terminal("/bin/login", name).password(secret).end(0))
        assert time.monotonic() - start > 0.9
        assert f"refused:{why}" in log().splitlines()[-1], log()
        assert records("/var/log/btmp")[-1][2] == shown
    assert answers == {b"Password: \r\nLogin incorrect\r\n"}, answers
    assert os.stat("/var/log/btmp").st_mode & 0o777 == 0o600
    assert records("/run/utmp") == records("/var/log/wtmp") == []
    put("/etc/nologin", "closed for repairs\n")
    assert b"closed for repairs" in Terminal("/bin/login", "ua").password().end(0)
    Path("/etc/nologin").unlink()
    Terminal("/bin/login", "ua", uid=2001).end(1)
    put("/etc/login.defs", "FAIL_DELAY 0\nLOGIN_RETRIES 2\nLOGIN_TIMEOUT 2\n")
    t = Terminal("/bin/login", "ua").password(b"x").expect(b"login: ").send(b"ua\n").password().send(b"exit\n")
    t.end(0)
    t = Terminal("/bin/login").expect(b"login: ")
    assert b"timed out" in t.end(0)


def test_aged_password():
    shadow("ua", 2, "0")
    before = Path("/etc/shadow").read_bytes()
    for program in (("/bin/login", "ua"), ("/bin/su", "ua")):
        uid = 2002 if "su" in program[0] else 0
        Terminal(*program, uid=uid).password().password(NEW, b"New password: ").password(b"other-one").end(1)
        Terminal(*program, uid=uid).password().password(GOOD, b"New password: ").password(GOOD).end(1)
        assert Path("/etc/shadow").read_bytes() == before
    t = Terminal("/bin/login", "ua").password().password(NEW, b"New password: ").password(NEW)
    t.send(b"exit\n").end(0)
    row = next(r for r in Path("/etc/shadow").read_text().splitlines() if r.startswith("ua:")).split(":")
    assert row[1].startswith("$6$rounds=500000$") and int(row[2]) == int(time.time() // 86400)
    assert sorted(p.name for p in Path("/etc").glob("*.lock")) == [".pwd.lock"]
    assert os.stat("/etc/shadow").st_mode & 0o777 == 0o600
    Terminal("/bin/su", "ua", "-c", "true", uid=2002).password(GOOD).end(1)
    Terminal("/bin/su", "ua", "-c", "true", uid=2002).password(NEW).end(0)
    # Past the grace period not even the right password changes it.
    shadow("ua", 2, "100")
    shadow("ua", 4, "10")
    shadow("ua", 6, "1")
    assert b"New password" not in Terminal("/bin/login", "ua").password(NEW).end(0)


def test_signals_restore_the_echo():
    for argv, uid in ((("/bin/login", "ua"), 0), (("/bin/su", "ua"), 2002), ((BINS / "sulogin",), 0)):
        t = Terminal(*argv, uid=uid).expect(b": ")
        assert not t.echo()
        t.child.send_signal(signal.SIGTERM)
        t.child.wait(20)
        assert t.echo() and t.child.returncode == -signal.SIGTERM, (argv, t.child.returncode)
        t.end()
    t = Terminal("/bin/su", "ua", uid=2002).expect(b": ").send(b"\x03")
    t.child.wait(20)
    assert t.echo() and t.child.returncode == -signal.SIGINT
    t.end()


def test_su():
    plain = Terminal("/bin/su", "ua", "-c", PROBE, "zero", uid=2002, env={"X": "kept"}).password().end(0)
    plain = plain.replace(b"\r", b"")
    assert b"\n2001\n2001\n2001 2100\nH=/home/ua S=/bin/sh U=ua P=/bin:/usr/bin T=xterm X=kept\n" in plain, plain
    assert plain.endswith(b"\n/\nend-zero\n"), plain
    full = Terminal("/bin/su", "-", "ua", "-c", PROBE, uid=2002, env={"X": "gone", "KEEP": "1"}).password().end(0)
    full = full.replace(b"\r", b"")
    assert b"P=/usr/bin:/bin:/usr/local/bin T=xterm X=\n0027\n/home/ua\n" in full, full
    root = Terminal("/bin/su", "-c", PROBE, uid=2002, env={"PATH": "/home/ub:/bin"}).password(ROOT_PW).end(0)
    assert b"P=/usr/sbin:/usr/bin:/sbin:/bin " in root, root
    Terminal("/bin/su", "ua", "-c", "exit 7", uid=2002).password().end(7)
    Terminal("/bin/su", "ua", "-c", "kill -9 $$", uid=2002).password().end(137)
    Terminal("/bin/su", "ua", "-s", "/nosh", uid=2002).password().end(127)
    assert "refused" not in log() and records("/var/log/btmp") == []
    # -m keeps the caller's SHELL and runs it. The target's shell is /bin/sh.
    kept = Terminal("/bin/su", "-m", "ua", "-c", "echo $HOME $SHELL $0", uid=2002,
                    env={"HOME": "/h", "SHELL": "/bin/ash"})
    assert b"/h /bin/ash ash\r\n" in kept.password().end(0)


def test_su_refusals():
    said = {Terminal("/bin/su", name, uid=2002).password(secret).end(1)
            for name, secret in (("ua", b"wrong"), ("missing", GOOD), ("svc", GOOD))}
    assert said == {b"Password: \r\nsu: Authentication failure\r\n"}, said
    assert [r[2] for r in records("/var/log/btmp")] == ["ua", "missing", "svc"]
    said = Terminal("/bin/su", uid=2001).end(1)
    assert b"only members of group wheel" in said and b"assword" not in said
    assert "refused:not-wheel" in log()
    assert b"only root" in Terminal("/bin/su", "-g", "root", "ua", uid=2002).password().end(1)
    assert b"no terminal" in subprocess.run(
        ["/bin/su", "ua"], user=2002, group=2002, start_new_session=True, capture_output=True).stderr
    # The record is written before the delay, and limits do not prevent it.
    count = len(records("/var/log/btmp"))
    logged = log().count("refused:password")
    put("/etc/login.defs", "FAIL_DELAY 5\n")
    t = Terminal("/bin/su", "ua", uid=2002, limit=0).password(b"wrong")
    while len(records("/var/log/btmp")) == count:
        assert t.child.poll() is None, (t.child.returncode, t.end())
        time.sleep(0.02)
    t.child.send_signal(signal.SIGINT)
    t.child.wait(20)
    t.end()
    assert log().count("refused:password") == logged + 1, log()
    # The caller's limit comes back for the program that runs.
    out = Terminal("/bin/su", "ua", "-c", "ulimit -f", uid=2002, limit=512 * 8).password().end(0)
    assert out.split()[-1] in (b"8", b"4"), out
    put("/etc/login.defs", "FAIL_DELAY 0\n")
    shadow("ua", 7, "1")
    Terminal("/bin/su", "ua", uid=2002).password().end(1)
    assert b"Authentication failure" in Terminal("/bin/su", "ua").end(1)


def test_su_passes_signals_on():
    t = Terminal("/bin/su", "ua", "-c", "trap 'echo bye; exit 3' TERM; echo ready; while :; do sleep 0.1; done", uid=2002)
    t.password().expect(b"ready")
    t.child.send_signal(signal.SIGTERM)
    assert b"bye" in t.end(-signal.SIGTERM)
    t = Terminal("/bin/su", "ua", "-c", "trap '' TERM; echo ready; while :; do sleep 0.1; done", uid=2002)
    t.password().expect(b"ready")
    start = time.monotonic()
    t.child.send_signal(signal.SIGTERM)
    t.end(-signal.SIGTERM)
    assert 1.5 < time.monotonic() - start < 10


def test_su_session_and_pty():
    # -c leaves the caller's terminal, so it cannot push input into it.
    t = Terminal("/bin/su", "ua", "-c", "true </dev/tty || echo none", uid=2002).password()
    assert b"none" in t.end(0)
    t = Terminal("/bin/su", "ua", "--session-command", "true </dev/tty && echo same", uid=2002).password()
    assert b"same" in t.end(0)
    t = Terminal("/bin/su", "-P", "ua", "-c", "tty; stty size; read x; echo got-$x; exit 5", uid=2002)
    fcntl.ioctl(t.master, termios.TIOCSWINSZ, struct.pack("4H", 33, 99, 0, 0))
    t.password().expect(b"/dev/pts/").expect(b"33 99").send(b"abc\n").expect(b"got-abc")
    t.child.wait(20)
    assert t.echo() and t.slave.encode() not in t.seen, t.seen
    t.end(5)


def test_runuser():
    run = lambda *a, **k: subprocess.run([BINS / "runuser", *a], capture_output=True, stdin=subprocess.DEVNULL, **k)
    assert run("-u", "ua", "--", "id", "-un").stdout == b"ua\n"
    assert run("-u", "ua", "id", "-u").returncode == 1
    both = run("-g", "extra", "-G", "tty", "ua", "-c", "id -g; id -G").stdout.split()
    assert both[0] == b"2100" and sorted(both[1:]) == [b"2100", b"5"], both
    assert run("-s", "/bin/sh", "svc", "-c", "id -u").stdout == b"101\n"
    for argv, text in ((("-u", "ua"), b"no command"), (("-u", "ua", "-l", "--", "id"), b"mutually exclusive"),
                       (("missing",), b"does not exist"), (("-g", "nog", "ua"), b"group nog does not exist")):
        done = run(*argv)
        assert done.returncode == 1 and text in done.stderr, done
    shutil.copy(BINS / "runuser", "/bin/runuser")
    os.chmod("/bin/runuser", 0o4755)
    refused = subprocess.run(["/bin/runuser", "-u", "root", "--", "id"], user=2001, capture_output=True)
    assert refused.returncode == 1 and refused.stdout == b"", refused


def test_default_environment():
    """runuser(1): USER and LOGNAME change unless the target is root. With -u,
    SHELL and PATH stay the caller's. su names root too, as the users suite's
    su-root-ok case requires."""
    caller = {"HOME": "/h", "SHELL": "/bin/ash", "USER": "caller", "LOGNAME": "caller", "PATH": "/bin:/usr/bin"}
    show = 'echo "$HOME $SHELL $USER $LOGNAME $PATH"'
    own = "/bin:/usr/bin"
    fixed = "/usr/sbin:/usr/bin:/sbin:/bin"
    for argv, want in (
        (("runuser", "-u", "ua", "--", "/bin/sh", "-c", show), f"/home/ua /bin/ash ua ua {own}"),
        (("runuser", "-u", "root", "--", "/bin/sh", "-c", show), f"/root /bin/ash caller caller {own}"),
        (("runuser", "-p", "-u", "ua", "--", "/bin/sh", "-c", show), f"/h /bin/ash caller caller {own}"),
        (("runuser", "ua", "-c", show), f"/home/ua /bin/sh ua ua {own}"),
        (("runuser", "root", "-c", show), f"/root /bin/sh caller caller {fixed}"),
        (("su", "root", "-c", show), f"/root /bin/sh root root {fixed}"),
    ):
        done = subprocess.run([BINS / argv[0], *argv[1:]], env=caller, capture_output=True, stdin=subprocess.DEVNULL)
        assert done.stdout.decode() == want + "\n", (argv, want, done)


def test_diagnostics_keep_bytes():
    bad = b"\xff"
    for tool, *argv in (("agetty", "-t", bad), ("getty", "-t", bad), ("agetty", "--nice", bad), ("agetty", b"../\xff"),
                        ("sulogin", "-t", bad), ("sulogin", b"no-\xff"), ("vlock", "-t", bad), ("vlock", bad)):
        done = subprocess.run([BINS / tool, *argv], capture_output=True, stdin=subprocess.DEVNULL, start_new_session=True)
        assert done.returncode == 1 and bad in done.stderr and "\ufffd".encode() not in done.stderr, (tool, argv, done)


def test_large_files_are_refused():
    """The account library's 1 MiB limit holds for each lookup, so a row
    behind it is not found and the file is not read to its end."""
    rows = Path("/etc/passwd").read_text().splitlines()
    padding = "\n" * 1_100_000
    put("/etc/passwd", padding + next(row for row in rows if row.startswith("ub:")) + "\n")
    # vlock checks for a terminal before it reads the account files.
    assert b"/etc/passwd: " in Terminal(BINS / "vlock", "-c", uid=2002).end(1)
    reset()
    put("/etc/hushlogins", padding + "ua\n")
    Terminal("/bin/login", "ua").password().send(b"exit\n").end(0)
    assert b"Last login" in Terminal("/bin/login", "ua").password().send(b"exit\n").end(0)
    put("/etc/hushlogins", "ua\n")
    assert b"Last login" not in Terminal("/bin/login", "ua").password().send(b"exit\n").end(0)
    Path("/etc/hushlogins").unlink()


def test_getty_issue_operand():
    put("/tmp/test.issue", "banner-text\n")
    show = subprocess.run([BINS / "agetty", "--show-issue", "-f", "test.issue"], cwd="/tmp", capture_output=True,
                          stdin=subprocess.DEVNULL)
    assert show.stdout == b"banner-text\n", show


def test_getty_speeds():
    """agetty(8), --keep-baud: a BREAK goes on to the listed speeds, and then
    back to the speed the line had, here the pseudoterminal's 38400."""
    t = Terminal(BINS / "agetty", "-s", "@line", "9600,1200", attach=False).expect(b"login: ")
    seen = []
    for _ in range(4):
        seen.append(termios.tcgetattr(t.master)[5])
        # A NUL stands for the BREAK, and Control-D sends it on.
        t.send(b"\x00\x04").expect(b"login: ")
    assert seen == [termios.B38400, termios.B9600, termios.B1200, termios.B38400], seen
    t.child.terminate()
    t.end()


def test_getty():
    put("/etc/issue", "line \\l\n")
    t = Terminal(BINS / "agetty", "@line", attach=False)
    line = t.slave.removeprefix("/dev/")
    screen = t.expect(b"login: ").seen
    assert b"\x1b[2J\r\nline " + line.encode() in screen, screen
    assert records("/run/utmp") == [(6, line, "LOGIN")]
    t.send(b"\n").expect(b"login: ").send(b"ua\n").password().expect(b"$ ").send(b"exit\n")
    t.child.wait(20)
    # The next getty takes the line back and closes the session.
    assert os.stat(t.slave).st_uid == 2001
    second = subprocess.Popen([BINS / "agetty", line], stdin=subprocess.DEVNULL, start_new_session=True)
    t.expect(b"login: ")
    assert [r[0] for r in records("/var/log/wtmp")] == [7, 8], records("/var/log/wtmp")
    assert os.stat(t.slave).st_uid == 0 and "cmd=logout" in log()
    t.send(b"-froot\n")
    assert second.wait(20) == 1
    Path("/etc/issue").unlink()
    for argv in (("@line", "-a", "ua"),):
        auto = Terminal(BINS / "agetty", *argv, attach=False)
        auto.expect(b"$ ").send(b"id -un; exit\n").expect(b"\nua\r").end(0)
        asked = auto.seen.replace(b"Last login: ", b"")
        assert b"assword" not in asked and b"login: " not in asked, auto.seen
    quiet = Terminal(BINS / "agetty", "-J", "-t", "1", "@line", attach=False)
    quiet.end(0)
    assert b"\x1b" not in quiet.seen, quiet.seen


def test_sulogin():
    Terminal(BINS / "sulogin").expect(b"continue): ").send(b"\x04").end(0)
    t = Terminal(BINS / "sulogin", "-p").password(b"wrong", b"continue): ").expect(b"Login incorrect")
    t.password(ROOT_PW, b"continue): ").send(b"echo $0 $(id -u); exit 4\n").expect(b"-sh 0")
    t.end(4)
    assert records("/var/log/btmp")[-1][2] == "root"
    Terminal(BINS / "sulogin", "-t", "1").end(0)
    Terminal(BINS / "sulogin", uid=2001).end(1)
    # A root password of a hash method sulogin cannot check is no reason for
    # --force to skip it: sulogin refuses as it does without --force.
    shadow("root", 1, "$y$j9T$0123456789abcdef$0123456789abcdefghijklmnopqrstuvwxyzABCDE")
    t = Terminal(BINS / "sulogin", "-e").expect(b"cannot be read").send(b"\n")
    assert b"# " not in t.end(1)
    shadow("root", 1, "!")
    t = Terminal(BINS / "sulogin").expect(b"locked").send(b"\n")
    assert b"# " not in t.end(1)
    # --force still waits for Enter at the console before the shell.
    t = Terminal(BINS / "sulogin", "-e").expect(b"continue): ").send(b"\r")
    t.expect(b"# ").send(b"exit\n").end(0)
    Terminal(BINS / "sulogin", "-e").expect(b"continue): ").send(b"\x04").end(0)


def test_vlock():
    locked = b"Press Enter to unlock it."
    for uid, env in ((0, {"USER": "ua"}), (2001, {})):
        t = Terminal(BINS / "vlock", uid=uid, env=env).expect(locked)
        # Keys, an empty line, and a wrong password leave it locked.
        t.send(b"\x03\x1a\x1c").send(b"\n").password(b"wrong").expect(locked).send(b"\x04")
        time.sleep(0.3)
        assert t.child.poll() is None, t.seen
        t.expect(locked).send(b"\n").password().end(0)
    t = Terminal(BINS / "vlock", env={"USER": "ua", "VLOCK_MESSAGE": "mine"}).expect(b"mine").expect(locked)
    t.send(b"\n").password(ROOT_PW).end(0)
    assert b"virtual console" in Terminal(BINS / "vlock", "-a").end(1)
    assert b"only root" in Terminal(BINS / "vlock", "-a", uid=2001).end(1)
    shadow("root", 1, "!")
    assert b"no password" in Terminal(BINS / "vlock", env={"USER": "svc"}).end(1)


def test_account_removal():
    def run(tool, *argv, code=0):
        done = subprocess.run([BINS / tool, *argv], capture_output=True)
        assert done.returncode == code, (tool, argv, done)

    run("addgroup", "new")
    run("addgroup", "--gid", "5", "other", code=21)
    run("addgroup", "new", code=11)
    run("addgroup", "--system", "sys")
    run("addgroup", "--system", "sys")
    run("addgroup", "--system", "new", code=13)
    run("addgroup", "--firstgid", "5", "--lastgid", "5", "full", code=22)
    run("addgroup", "Bad:name", code=31)
    run("addgroup", "a", "b", code=51)
    group = Path("/etc/group").read_text()
    assert "new:x:1000:\n" in group and "sys:x:100:\n" in group, group
    run("delgroup", "--system", "new", code=13)
    run("delgroup", "--system", "gone")
    run("delgroup", "gone", code=12)
    run("delgroup", "ua", code=82)
    run("delgroup", "--only-if-empty", "extra", code=41)
    run("deluser", "ub", "extra", code=42)
    run("deluser", "ua", "ua", code=43)
    run("deluser", "ua", "extra")
    run("delgroup", "--only-if-empty", "extra")
    run("deluser", "--group", "new")
    run("deluser", "root", code=55)
    run("deluser", "--system", "ua", code=13)
    run("deluser", "--shell", "x", "ua", code=51)
    put("/home/ub/file", "x")
    os.symlink("/etc", "/home/ub/link")
    run("deluser", "--remove-home", "ub")
    assert not Path("/home/ub").exists() and Path("/etc/passwd").exists()
    for name in ("passwd", "shadow", "group"):
        text = Path("/etc", name).read_text()
        # Whole fields: a random hash can contain the letters of a name.
        assert not {"ub", "extra"} & set(re.split("[:,\n]", text)), text
    assert os.stat("/etc/shadow").st_mode & 0o777 == 0o600
    assert subprocess.run([BINS / "deluser", "ua"], user=2001, capture_output=True).returncode == 54


def test_interrupted_writer():
    """A kill at any moment leaves each file whole, and the recovery child
    leaves the state before or after the edit, no secret copies, and no locks."""
    names = ("group", "gshadow", "passwd", "shadow")
    state = lambda: tuple(Path("/etc", name).read_bytes() for name in names)
    rows = [row.split(":") for row in Path("/etc/group").read_text().splitlines()]
    put("/etc/gshadow", "".join(f"{row[0]}:!::{row[3]}\n" for row in rows), 0o600)

    def leftovers():
        found = {p.name for p in Path("/etc").iterdir()}
        return {n for n in found if n.endswith(("+", ".lock")) or n.startswith(".account-edit")} - {".pwd.lock"}

    def run(tool):
        subprocess.run([BINS / tool, "kill"], check=True, capture_output=True)

    old = state()
    start = time.monotonic()
    run("addgroup")
    whole = time.monotonic() - start
    new = state()
    # The edit changes group and gshadow, 2 of the 4 files.
    assert [a != b for a, b in zip(old, new)] == [True, True, False, False], new
    run("delgroup")
    assert state() == old
    ends = []
    for step in range(20):
        child = subprocess.Popen([BINS / "addgroup", "kill"], stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        time.sleep(whole * step / 16)
        child.kill()
        status = child.wait()
        found = state()
        # gshadow is renamed before group. The set is not one transaction.
        assert found in (old, (old[0], *new[1:]), new), (status, found)
        deadline = time.monotonic() + 10
        while leftovers():
            assert time.monotonic() < deadline, leftovers()
            time.sleep(0.002)
        found = state()
        # No later command has run, so this is what the recovery left.
        assert found in ((new,) if status == 0 else (old, new)), (status, found)
        assert status in (0, -signal.SIGKILL), (status, child.stdout.read())
        child.stdout.close()
        ends.append(status)
        if found == new:
            run("delgroup")
            assert state() == old
    assert -signal.SIGKILL in ends, ends


def run_all(cases):
    failed = False
    for name, case in list(cases.items()):
        if name.startswith("test_") and (len(sys.argv) < 3 or name in sys.argv[2:]):
            reset()
            try:
                case()
                print("ok", name, flush=True)
            except Exception:
                failed = True
                print("FAILED", name, flush=True)
                traceback.print_exc()
    sys.exit(failed)


if __name__ == "__main__":
    install()
    run_all(globals())
