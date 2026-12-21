"""Run against standalone binaries in the directory given as the first argument."""
import os
import fcntl
from pathlib import Path
import subprocess
import sys
import tempfile

bins = Path(sys.argv[1]).resolve()
with tempfile.TemporaryDirectory(dir=".") as temp:
    etc = Path(temp).resolve() / "etc"
    etc.mkdir(mode=0o755)
    def put(name, data, mode=0o644):
        path = etc / name
        path.write_bytes(data)
        path.chmod(mode)

    def run(tool, *args, data=b"", success=True, editor=None, says=b""):
        env = os.environ.copy()
        if editor:
            env.update(VISUAL=str(editor), EDITOR=str(editor))
        result = subprocess.run([bins / tool, "--root", etc.parent, *args],
                                input=data, capture_output=True, env=env, check=False)
        assert result.returncode >= 0 and (result.returncode == 0) == success, (tool, result)
        assert says in result.stderr, (tool, result)
        return result.stdout

    put("passwd", b"a:x:1000:1000::/home/a:/bin/sh\nb:x:1001:1000::/:/bin/sh\n")
    put("shadow", b"a:!:1:0:99999:7:::\nb:!:1:0:99999:7:::\n", 0o600)
    put("group", b"staff:x:1000:\nwheel:x:10:\nusers:x:100:a\n")
    # Recreate the links left by a writer and cleaner that both exited.
    child = subprocess.Popen([sys.executable, "-c", "pass"])
    assert child.wait() == 0
    stale = etc / f".account-edit-{child.pid}"
    stale.mkdir(mode=0o700)
    marker = stale / "pid"
    marker.write_text(f"{child.pid}\n")
    marker.chmod(0o600)
    for name in ("passwd", "shadow", "group", "gshadow"):
        os.link(marker, etc / (name + ".lock"))
    # Without its state file the journal stays, and the command names it.
    run("chfn", "-f", "After", "a", success=False, says=os.fsencode(stale))
    assert marker.exists() and (etc / "passwd.lock").exists()
    (stale / "editing").touch(mode=0o600)
    run("chfn", "-f", "After", "a")
    assert not stale.exists() and not (etc / "passwd.lock").exists()

    before = (etc / "passwd").read_bytes()
    run("chfn", "-f", "x" * 600, "-r", "y" * 420, "a", success=False)
    assert (etc / "passwd").read_bytes() == before

    def passwd_status(*args):
        return subprocess.run([bins / "passwd", "--root", etc.parent, *args],
                              capture_output=True, check=False).returncode

    codes = [passwd_status("-S", "absent"), passwd_status("-n", "abc", "a"),
             passwd_status("--unknown"), passwd_status("-u", "a")]
    put("shadow.lock", f"{os.getpid()}\n".encode(), 0o600)
    codes.append(passwd_status("-e", "a"))
    assert codes == [1, 6, 6, 3, 5], codes
    (etc / "shadow.lock").unlink()

    run("chfn", "-f", b"A\xff", "-r", "9", "-w", "123", "a")
    before = (etc / "passwd").read_bytes()
    assert b":A\xff,9,123,:" in before
    run("chfn", "-f", "A:0:0", "a", success=False)
    assert (etc / "passwd").read_bytes() == before
    run("gpasswd", "-A", "a", "-M", "b", "wheel")
    assert b"wheel:!:a:b\n" in (etc / "gshadow").read_bytes()
    run("gpasswd", "-a", "a", "wheel")
    run("gpasswd", "-d", "b", "wheel")
    assert b"wheel:x:10:a\n" in (etc / "group").read_bytes()
    assert b"wheel:!:a:a\n" in (etc / "gshadow").read_bytes()
    run("adduser", "--disabled-password", "--no-create-home", "demo")
    assert b"users:x:100:a,demo\n" in (etc / "group").read_bytes()
    assert b"users:!::a,demo\n" in (etc / "gshadow").read_bytes()
    run("adduser", "--system", "--home", "/service", "service")
    assert (etc.parent / "service").stat().st_mode & 0o777 == 0o755

    run("adduser", "--system", "--group", "daemonx")
    assert b":/nonexistent:/usr/sbin/nologin\n" in (etc / "passwd").read_bytes()
    before = (etc / "shadow").read_bytes()
    run("chpasswd", "-c", "SHA256", "-s", "1000", data=b"a:secret22\n", success=False)
    assert (etc / "shadow").read_bytes() == before

    shadow = etc / "shadow"
    before = shadow.read_bytes()
    run("chpasswd", "-c", "SHA256", data=b"a:secret\xff1\nabsent:secret22\n", success=False)
    assert shadow.read_bytes() == before
    run("chpasswd", "-c", "SHA512", data=b"a:secret\xff1\nb:secret\xff1\n")
    hashes = [row.split(b":")[1] for row in shadow.read_bytes().splitlines()[:2]]
    assert all(h.startswith(b"$6$rounds=500000$") for h in hashes) and hashes[0] != hashes[1]
    run("passwd", "-l", "a")
    assert b"a:!" + hashes[0] in shadow.read_bytes()
    run("passwd", "-u", "a")
    run("passwd", "-e", "a")
    assert b"a:" + hashes[0] + b":0:" in shadow.read_bytes()
    run("passwd", "-d", "a")
    assert run("passwd", "-S", "a").startswith(b"a NP ")
    before = shadow.read_bytes()
    editor = etc.parent / "editor"
    editor.write_text('#!/bin/sh\nprintf "bad\\n" > "$1"\n')
    editor.chmod(0o700)
    run("vipw", "-s", editor=editor, success=False)
    assert shadow.read_bytes() == before
    assert sorted(p.name for p in etc.iterdir()) == [".pwd.lock", "group", "gshadow", "passwd", "shadow"]
    foreign = etc / "group.lock"
    foreign.write_bytes(b"busy")
    # The staged file belongs to the holder of that lock.
    staged = etc / "group+"
    staged.write_bytes(b"staged")
    run("gpasswd", "-a", "b", "wheel", success=False)
    assert foreign.read_bytes() == b"busy" and not (etc / "passwd.lock").exists()
    assert staged.read_bytes() == b"staged"
    staged.unlink()
    foreign.unlink()

    # The editor announces readiness only after the private copy exists.
    editor.write_text('#!/bin/sh\nprintf "ready\\n"\nread end\n')
    writer = subprocess.Popen([bins / "vipw", "-s", "--root", etc.parent],
                              env=dict(os.environ, VISUAL=str(editor)),
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    assert writer.stdout.readline() == b"ready\n"
    assert all((etc / (n + ".lock")).exists() for n in ("passwd", "group", "shadow", "gshadow"))
    with (etc / ".pwd.lock").open("r+") as lock:
        try:
            fcntl.lockf(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            pass
        else:
            raise AssertionError("editor ran without the shared password lock")
        writer.kill()
        writer.communicate(timeout=10)
        assert writer.returncode == -9
        fcntl.lockf(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    assert shadow.read_bytes() == before
    assert sorted(p.name for p in etc.iterdir()) == [".pwd.lock", "group", "gshadow", "passwd", "shadow"]
