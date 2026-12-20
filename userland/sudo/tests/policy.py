"""Drive sudo and visudo with their privileges, as root, in a container.

The first argument is a directory of Linux builds: sudo, visudo, and chpasswd.
The test replaces the account files and /etc/sudoers, so it runs only where
/.dockerenv exists. The container needs the SYS_RESOURCE capability.
"""
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "crates/bu-login/tests"))
from sessions import BINS, GOOD, Terminal, log, put, run_all, shadow

ROOT_RULE = "root ALL=(ALL:ALL) ALL\n"
ASK = b"[sudo] password for ub: "
SUDO = "/usr/bin/sudo"
OLD = Path("/etc/sudo.policy")
DONE = Path("/etc/.sudo-policy-migrated")


def policy(text, mode=0o440):
    for path in (OLD, DONE, Path("/etc/sudoers")):
        path.unlink(missing_ok=True)
    shutil.rmtree("/etc/sudoers.d", ignore_errors=True)
    shutil.rmtree("/run/sudo", ignore_errors=True)
    put("/etc/sudoers", text, mode)


def install():
    # Off Breenix the account store expects files of the effective group, so
    # sudo is also set-group-ID here. Breenix installs it as mode 4755.
    for name, path, mode in (("sudo", SUDO, 0o6755), ("visudo", "/usr/sbin/visudo", 0o755)):
        shutil.copy(BINS / name, path)
        os.chown(path, 0, 0)
        os.chmod(path, mode)


def plain(*argv, uid=2001, groups=(2001,), env=None, **kw):
    """sudo without a terminal."""
    done = subprocess.run([SUDO, *argv], user=uid, group=uid or 0, extra_groups=groups, cwd="/",
                          start_new_session=True, capture_output=True, env={"PATH": "/bin", **(env or {})},
                          **({} if "input" in kw else {"stdin": subprocess.DEVNULL}), **kw)
    return done.returncode, done.stdout, done.stderr


def last():
    return log().splitlines()[-1]


def test_password_and_cache():
    policy("%wheel ALL=(root) ALL\n")
    script = ("sudo id -u; sudo -n id -g; sudo -n -k id -u || echo fresh; sudo -k; sudo -n id -u || echo forgotten;"
              "sudo -N true; sudo -n true || echo unrecorded; sudo -v; sudo -n echo renewed; sudo -K; sudo -n -v || echo none")
    t = Terminal("/bin/sh", "-c", script, uid=2002)
    t.password(GOOD, ASK).expect(b"\r\n0\r\n0\r\n").expect(b"fresh").expect(b"forgotten")
    t.password(GOOD, ASK).expect(b"unrecorded").password(GOOD, ASK).expect(b"renewed").expect(b"none")
    assert t.end(0).count(ASK) == 3
    assert GOOD.decode() not in log() and "result=ok cmd=/usr/bin/id -u" in log(), log()
    # Another terminal asks again, and so does a timeout of 0 minutes.
    Terminal(SUDO, "true", uid=2002).password(GOOD, ASK).end(0)
    assert b"a password is required" in Terminal(SUDO, "-n", "true", uid=2002).end(1)
    assert "refused:password-required" in last()
    policy("Defaults timestamp_timeout=0\n%wheel ALL=(root) ALL\n")
    Terminal("/bin/sh", "-c", "sudo true; sudo true", uid=2002).password(GOOD, ASK).password(GOOD, ASK).end(0)
    for path in ("/run/sudo", "/run/sudo/ts"):
        assert not Path(path).exists(), path


def test_records_are_private():
    policy("%wheel ALL=(root) ALL\n")
    hold = "sudo true; echo held; read x; sudo -n true && echo valid; echo over"
    t = Terminal("/bin/sh", "-c", hold, uid=2002).password(GOOD, ASK).expect(b"held")
    own = Path("/run/sudo/ts/2002")
    assert [os.stat(p).st_mode & 0o777 for p in ("/run/sudo", "/run/sudo/ts", own)] == [0o700] * 3
    record, = own.iterdir()
    assert os.stat(record).st_mode & 0o777 == 0o600 and os.stat(record).st_uid == 0
    # A record of another session with the same number.
    text = record.read_text().split()
    text[2] = str(int(text[2]) - 1)
    record.write_text(" ".join(text) + "\n")
    t.send(b"\n").expect(b"a password is required").expect(b"over").end(0)


def test_wrong_passwords():
    policy("Defaults passwd_tries=2\n%wheel ALL=(root) ALL\n")
    seen = Terminal(SUDO, "id", uid=2002).password(b"bad", ASK).password(b"", ASK).end(1)
    assert b"Sorry, try again.\r\n" in seen and b"sudo: 2 incorrect password attempts" in seen, seen
    assert b"uid=" not in seen and log().count("refused:password ") == 2, log()
    Terminal(SUDO, "true", uid=2002).password(b"bad", ASK).password(GOOD, ASK).end(0)
    # The record comes before the delay, and a limit does not prevent it.
    put("/etc/login.defs", "FAIL_DELAY 5\n")
    count = log().count("refused:password ")
    t = Terminal(SUDO, "true", uid=2002, limit=0).password(b"bad", ASK)
    end = time.monotonic() + 20
    while log().count("refused:password ") == count:
        assert t.child.poll() is None and time.monotonic() < end, t.seen
        t.pump(0.02)
    t.child.send_signal(signal.SIGINT)
    t.child.wait(20)
    t.end()
    assert log().count("refused:password ") == count + 1, log()


def test_a_guess_cannot_be_hidden():
    policy("%wheel ALL=(root) ALL\n")
    t = Terminal(SUDO, "true", uid=2002).expect(ASK)
    kill = subprocess.run(["/bin/sh", "-c", f"kill -KILL {t.child.pid}"], user=2002, group=2002, extra_groups=(),
                          capture_output=True)
    assert kill.returncode != 0 and t.child.poll() is None, kill
    t.send(GOOD + b"\n").end(0)


def test_a_signal_during_the_check_ends_sudo():
    policy("%wheel ALL=(root) ALL\n")
    t = Terminal(SUDO, "-k", "sh", "-c", "echo RAN", uid=2002).password(GOOD, ASK)
    # The echo comes back between the last byte of the password and the check.
    end = time.monotonic() + 20
    while not t.echo():
        assert t.child.poll() is None and time.monotonic() < end, t.seen
    t.child.send_signal(signal.SIGINT)
    assert b"RAN" not in t.end(-signal.SIGINT)


def test_a_password_that_must_be_changed():
    policy("%wheel ALL=(root) ALL\n")
    shadow("ub", 2, "0")
    seen = Terminal(SUDO, "id", uid=2002).password(GOOD, ASK).end(1)
    assert b"has expired; change it with passwd" in seen and b"uid=" not in seen, seen
    assert "refused:password-expired" in last()


def test_signals_restore_the_echo():
    policy("%wheel ALL=(root) ALL\n")
    t = Terminal(SUDO, "true", uid=2002).expect(ASK)
    assert not t.echo()
    t.send(b"\x03")
    t.child.wait(20)
    assert t.echo() and t.child.returncode == -signal.SIGINT
    t.end()


def test_stdin_and_prompts():
    policy("%wheel ALL=(root) ALL\n")
    status, out, err = plain("-S", "-p", "%u to %U %%:", "cat", uid=2002, groups=(2002, 10), input=GOOD + b"\nrest\n")
    assert (status, out, err) == (0, b"rest\n", b"ub to root %:"), (status, out, err)
    status, out, err = plain("-k", "true", uid=2002, groups=(2002, 10))
    assert status == 1 and b"a terminal is required" in err, err
    status, out, err = plain("-S", "-k", "true", uid=2002, groups=(2002, 10), input=b"")
    assert status == 1 and b"no password was provided" in err, err


def test_who_may_not():
    policy(ROOT_RULE + "ub ALL=(root) NOPASSWD: /bin/true, (ua) /usr/bin/id\n%#0 ALL=(root) NOPASSWD: ALL\n")
    t = Terminal(SUDO, "id", uid=2001).password(GOOD, b"for ua: ")
    assert b"ua is not in the sudoers file." in t.end(1)
    assert "refused:policy" in last()
    Terminal(SUDO, "true", uid=2002).end(0)
    seen = Terminal(SUDO, "-u", "ua", "/bin/true", uid=2002).password(GOOD, ASK).end(1)
    assert b"Sorry, user ub is not allowed to execute '/usr/bin/true' as ua on " in seen, seen
    # An account without a login shell, or past its end, has no rights to lend.
    assert b"may not use sudo" in plain("-n", "true", uid=101, groups=())[2]
    policy("ALL ALL=(root) NOPASSWD: ALL\n")
    assert plain("-n", "id", "-u")[:2] == (0, b"0\n")
    shadow("ua", 7, "1")
    status, out, err = plain("-n", "id", "-u")
    assert (status, out) == (1, b"") and b"may not use sudo" in err, err
    assert plain("-n", "id", uid=4242, groups=())[::2] == (1, b"sudo: you do not exist in the passwd database\n")


def test_unsafe_policies_refuse_everyone():
    rule = ROOT_RULE + "ALL ALL=(ALL:ALL) NOPASSWD: ALL\n@includedir /etc/sudoers.d\n"

    def refused(text):
        for uid in (0, 2001):
            status, out, err = plain("-n", "id", uid=uid, groups=())
            assert (status, out) == (1, b"") and text in err, (uid, err)
            assert err.endswith(b"sudo: no valid sudoers sources found, quitting\n"), err

    for mode, text in ((0o442, b"is world writable"), (0o460, b"is group writable")):
        policy(rule, mode)
        refused(text)
    policy(rule)
    os.chown("/etc/sudoers", 2001, 0)
    refused(b"is owned by uid 2001, should be 0")
    os.chown("/etc/sudoers", 0, 2001)
    refused(b"is owned by gid 2001, should be 0")
    policy(rule + "ua ALL=(root) /bin/id :\n")
    refused(b"/etc/sudoers:4:")
    policy("")
    Path("/etc/sudoers").unlink()
    refused(b"/etc/sudoers: ")
    policy(rule)
    put("/etc/sudoers.d/10-more", "Nonsense\n", 0o440)
    refused(b"/etc/sudoers.d/10-more:1:")
    put("/etc/sudoers.d/10-more", "ua ALL=(root) !ALL\n", 0o440)
    put("/etc/sudoers.d/ignored.bak", "Nonsense\n", 0o440)
    assert plain("-n", "id", "-u", uid=2002, groups=())[0] == 0
    assert plain("-n", "id", "-u")[0] == 1
    os.chmod("/etc/sudoers.d", 0o777)
    refused(b"/etc/sudoers.d is world writable")
    # The name in the message has its own bytes.
    odd = b"/etc/d\xff"
    os.mkdir(odd)
    os.chmod(odd, 0o777)
    try:
        policy(ROOT_RULE.encode() + b"@includedir " + odd + b"\n")
        refused(odd + b" is world writable")
    finally:
        os.rmdir(odd)


def test_identities():
    policy("ua ALL=(ub:extra) NOPASSWD: ALL, (:tty) NOPASSWD: ALL\n")
    show = ("sh", "-c", "id -u; id -g; id -G")
    assert plain("-n", "-u", "ub", *show)[1] == b"2002\n2002\n2002 10\n"
    assert plain("-n", "-u", "#2002", "-g", "extra", *show)[1].split()[:2] == [b"2002", b"2100"]
    out = plain("-n", "-g", "tty", *show)[1].split()
    assert out[:2] == [b"2001", b"5"] and b"0" not in out, out
    assert sorted(plain("-n", "-P", "-u", "ub", *show)[1].split()[2:]) == [b"2001", b"2002"]
    for argv in (("-u", "root"), ("-g", "root"), ("-u", "ub", "-g", "tty"), ()):
        assert plain("-n", *argv, "id")[:2] == (1, b""), argv
    assert plain("-u", "nobody-here", "id")[2] == b"sudo: unknown user nobody-here\n"
    assert plain("-g", "nogroup-here", "id")[2] == b"sudo: unknown group nogroup-here\n"


def test_environment_shells_and_limits():
    policy('Defaults secure_path="/usr/bin:/bin"\nua ALL=(ub) NOPASSWD: ALL, NOSETENV: /usr/bin/env\n')
    caller = {"PATH": "/home/ua:/bin", "LD_PRELOAD": "/x.so", "X": "leak", "TERM": "xterm", "HOME": "/home/ua"}
    got = dict(line.split("=", 1) for line in plain("-u", "ub", "env", env=caller)[1].decode().splitlines())
    assert got == {"PATH": "/usr/bin:/bin", "TERM": "xterm", "HOME": "/home/ub", "USER": "ub", "LOGNAME": "ub",
                   "MAIL": "/var/mail/ub", "SHELL": "/bin/sh", "SUDO_USER": "ua", "SUDO_UID": "2001", "SUDO_GID": "2001",
                   "SUDO_HOME": "/home/ua", "SUDO_COMMAND": "/usr/bin/env"}, got
    assert b"not allowed to preserve the environment" in plain("-E", "-u", "ub", "env", env=caller)[2]
    assert b"variables: X" in plain("-u", "ub", "X=1", "env", env=caller)[2]
    assert plain("-E", "-u", "ub", "sh", "-c", "echo $X $HOME", env=caller)[1] == b"leak /home/ua\n"
    # -i is a login shell at home, which expands the $ words, and -s is the caller's shell in place.
    script = "echo $0 $HOME; pwd; umask"
    assert plain("-i", "-u", "ub", "sh", "-c", script)[1] == b"-sh /home/ub\n/home/ub\n0022\n"
    assert plain("-i", "-u", "ub", input=b"echo $0\n")[1] == b"-sh\n"
    assert plain("-s", "-u", "ub", input=b"pwd; id -u\n", env={"SHELL": "/bin/sh"})[1] == b"/\n2002\n"
    words = ["a b", "$(id)", ";id", "", "l\nm", "'\"\\"]
    want = "".join(f"<{word}>" for word in words).encode()
    for shell in ("-i", "-s"):
        assert plain(shell, "-u", "ub", "printf", "<%s>", *words)[1] == want
    status, out, err = plain("-u", "ub", "sh", "-c", "umask; ls /proc/self/fd | wc -l", pass_fds=(0, 1, 2), umask=0o077)
    assert out.split()[0] == b"0077" and int(out.split()[1]) == 4, out
    out = Terminal(SUDO, "-u", "ub", "sh", "-c", "ulimit -f", uid=2001, limit=512 * 8).end(0)
    assert out.split()[-1] in (b"8", b"4"), out
    assert plain("-u", "ub", "sh", "-c", "exit 7")[0] == 7


def test_listing():
    policy('Defaults env_reset\n%wheel ALL=(root) ALL\n'
           'ub ALL=(root) NOPASSWD: /bin/true, PASSWD: /usr/bin/id "", (ua : tty) SETENV: /bin/ls /srv\n')
    status, out, err = plain("-l", uid=2002, groups=(2002, 10))
    assert status == 0, err
    out = out.decode()
    assert "(root) ALL\n" in out and 'NOPASSWD: /bin/true, PASSWD: /usr/bin/id ""\n' in out, out
    assert "(ua : tty) " in out and "SETENV: /bin/ls /srv\n" in out, out
    assert plain("-l", "true", uid=2002, groups=(2002, 10))[:2] == (0, b"/usr/bin/true\n")
    assert plain("-l", "-U", "ub", "id", "-u", uid=0, groups=())[:2] == (0, b"/usr/bin/id -u\n")
    assert b"not allowed to run sudo" in plain("-l", "-U", "ua", uid=0, groups=())[1]
    status, out, err = plain("-l", "-U", "root", "-n", uid=2002, groups=(2002, 10))
    assert status == 0 or b"not allowed to list" in err, err
    policy("ua ALL=(root) NOPASSWD: /bin/true\nub ALL=(root) ALL\n")
    status, out, err = plain("-l", "-U", "ub")
    assert (status, out) == (1, b"") and b"not allowed to list the rules of ub" in err, err


def test_bytes_pass_through():
    policy("ua ALL=(root) NOPASSWD: ALL, !/bin/printf b?d\n")
    bad = b"b\xffd"
    assert plain("printf", "%s", bad, "x")[1] == bad + b"x"
    # A byte that is no character is one for a wildcard.
    status, out, err = plain("-n", "printf", bad)
    assert (status, out) == (1, b""), (status, out, err)
    assert plain("-i", "printf", "%s", bad)[1] == bad
    for argv in (("-u", bad, "id"), ("-g", bad, "id"), (bad,), (b"--" + bad,), (b"A" + bad + b"=1",)):
        status, out, err = plain(*argv)
        assert status == 1 and (bad in err or argv[0].startswith(b"A")) and "\ufffd".encode() not in err, err
    put("/etc/sudoers", b"ua ALL=(root) NOPASSWD: /bin/echo " + bad + b"\n", 0o440)
    assert plain("-n", "echo", bad)[1] == bad + b"\n" and plain("-n", "echo", "bxd")[0] == 1
    assert bad in plain("-l")[1]


def test_background():
    policy("ua ALL=(root) NOPASSWD: ALL\n")
    read, write = os.pipe()
    child = subprocess.Popen([SUDO, "-b", "sh", "-c", "read x; echo $x"], user=2001, group=2001, extra_groups=(),
                             stdin=subprocess.PIPE, stdout=write, env={"PATH": "/bin"})
    os.close(write)
    assert child.wait(20) == 0
    child.stdin.write(b"later\n")
    child.stdin.close()
    assert os.read(read, 64) == b"later\n"
    os.close(read)


def test_the_old_policy_is_migrated():
    policy("")
    Path("/etc/sudoers").unlink()
    put(OLD, "permit ub as ua cmd /usr/bin/id nopass\npermit %wheel as root\n", 0o440)
    wheel = {"uid": 2002, "groups": (2002, 10)}
    # Before the migration the old file speaks, and sudo writes no policy.
    assert plain("-n", "-u", "ua", "id", "-u", **wheel)[1] == b"2001\n"
    assert b"a password is required" in plain("-n", "id", **wheel)[2]
    assert not Path("/etc/sudoers").exists() and not DONE.exists()
    subprocess.run(["/usr/sbin/visudo", "-c"], check=True, capture_output=True)
    done = subprocess.run(["/usr/sbin/visudo"], env={"EDITOR": "/bin/true"}, capture_output=True)
    assert done.returncode == 0 and b"/etc/sudoers unchanged" in done.stderr, done
    stat = os.stat("/etc/sudoers")
    assert (stat.st_uid, stat.st_gid, stat.st_mode & 0o7777) == (0, 0, 0o440) and DONE.exists() and OLD.exists()
    assert plain("-n", "-u", "ua", "id", "-u", **wheel)[1] == b"2001\n"
    # From here on the old file has no effect.
    Path("/etc/sudoers").unlink()
    assert b"no valid sudoers sources" in plain("-n", "-u", "ua", "id", **wheel)[2]
    # An unusable one waits for its repair.
    policy("")
    Path("/etc/sudoers").unlink()
    put(OLD, "permit ub as ua cmd /usr/bin/id nopass\n", 0o644)
    done = subprocess.run(["/usr/sbin/visudo"], env={"EDITOR": "/bin/true"}, capture_output=True)
    assert done.returncode == 1 and b"repair or remove it first" in done.stderr, done
    assert plain("-n", "-u", "ua", "id", **wheel)[0] == 1
    assert not Path("/etc/sudoers").exists() and not DONE.exists()
    OLD.chmod(0o440)
    assert subprocess.run(["/usr/sbin/visudo"], env={"EDITOR": "/bin/true"}, capture_output=True).returncode == 0
    assert DONE.exists() and plain("-n", "-u", "ua", "id", "-u", **wheel)[1] == b"2001\n"


def test_visudo():
    policy(ROOT_RULE)
    put("/tmp/edit", "#!/bin/sh\ncat /tmp/new > \"$1\"\n", 0o755)

    def visudo(text, answer=b""):
        put("/tmp/new", text)
        done = subprocess.run(["/usr/sbin/visudo"], env={"EDITOR": "/tmp/edit"}, input=answer, capture_output=True)
        return done.returncode, done.stderr

    os.chmod("/etc/sudoers", 0o644)
    assert subprocess.run(["/usr/sbin/visudo", "-c"], capture_output=True).returncode == 1
    good = ROOT_RULE + "ua ALL=(root) NOPASSWD: /usr/bin/id\n"
    assert visudo(good) == (0, b"")
    assert Path("/etc/sudoers").read_text() == good and os.stat("/etc/sudoers").st_mode & 0o7777 == 0o440
    assert plain("-n", "id", "-u")[1] == b"0\n"
    status, err = visudo(good + "ua ALL=(root\n", b"x\n")
    assert b"/etc/sudoers:3:" in err and b"What now? " in err, err
    assert Path("/etc/sudoers").read_text() == good and not Path("/etc/sudoers.tmp").exists()
    # An include that sudo would refuse is an error, not a lockout.
    put("/etc/sudoers.extra", "", 0o664)
    os.makedirs("/etc/sudoers.more", exist_ok=True)
    os.chmod("/etc/sudoers.more", 0o775)
    for line, name in (("@include /etc/sudoers.extra\n", b"/etc/sudoers.extra"),
                       ("@includedir /etc/sudoers.more\n", b"/etc/sudoers.more")):
        status, err = visudo(good + line, b"x\n")
        assert name + b" is group writable" in err and b"What now? " in err, err
        assert Path("/etc/sudoers").read_text() == good
        assert plain("-n", "id", "-u")[1] == b"0\n"
    done = subprocess.run(["/usr/sbin/visudo"], user=2001, group=2001, extra_groups=(), capture_output=True,
                          env={"EDITOR": "/tmp/edit"})
    assert done.returncode == 1 and Path("/etc/sudoers").read_text() == good, done


install()
run_all(globals())
