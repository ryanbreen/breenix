"""Run with the ARM64 Linux binary directory and the B1 capture image as arguments."""
from pathlib import Path
import struct
import subprocess
import sys
import tempfile

binaries = Path(sys.argv[1]).resolve()
image = sys.argv[2]
with tempfile.TemporaryDirectory(dir=binaries) as directory:
    live = Path(directory) / "utmp"
    # Docker allocates pts/0 in a private devpts instance. Include a second
    # terminal so an unfiltered who cannot pass the -m check.
    with live.open("wb") as records:
        for tty, name in [(b"pts/0", b"longusername12345"), (b"tty91", b"other")]:
            records.write(struct.pack(
                "<h2xi32s4s32s256s12xq48x", 7, 1, tty, b"id", name,
                b"a-very-long-host-name", 1704067200,
            ))
    def rows(*args):
        return subprocess.check_output([
            "docker", "run", "--rm", "--network=none", "-t",
            "-v", f"{binaries}:/commands:ro", "-v", f"{live}:/run/utmp:ro",
            "-e", "LC_ALL=C", "-e", "TZ=UTC", image, "/commands/" + args[0], *args[1:],
        ], text=True).splitlines()

    assert rows("who", "-m") == [
        "longusername12345 pts/0        Jan  1 00:00 (a-very-long-host-name)"
    ]
    heading, session = rows("pinky", "-s", "longusername12345")
    assert heading.endswith("When         Where")
    assert session.startswith("longusername12345 ") and "pts/0" in session
    assert session.endswith("Jan  1 00:00 a-very-long-host-name")
    _, heading, session = rows("w", "longusername12345")
    assert heading == "USER     TTY      FROM             LOGIN@   IDLE   JCPU   PCPU  WHAT"
    assert session.startswith("longuser pts/0    a-very-long-host 01Jan24 ")
    assert session[64:].startswith("/commands/w ")
    short, = rows("w", "-hsfi", "longusername12345")
    assert short.startswith("longuser pts/0     ")
    assert short[26:].startswith("/commands/w ")
