"""Drive only private, pre-bound sockets and a newly allocated PTY."""

import os
from pathlib import Path
import socket
import subprocess
import tempfile
import unittest


SOCAT = Path(__file__).resolve().parents[2] / "target/debug/socat"


def listener(family, address):
    sock = socket.socket(family)
    sock.bind(address)
    sock.listen(1)
    sock.settimeout(5)
    return sock


class Relay(unittest.TestCase):
    def child(self, *args):
        proc = subprocess.Popen([SOCAT, "-T3", *args], stdin=subprocess.DEVNULL)
        self.addCleanup(proc.wait, timeout=5)
        return proc

    def test_reply_after_half_close(self):
        with tempfile.TemporaryDirectory(dir=".") as work:
            path = os.fsencode(work) + b"/socket\xc3\xbf"
            host = socket.inet_ntoa(socket.INADDR_LOOPBACK.to_bytes(4, "big"))
            with listener(socket.AF_UNIX, path) as local, listener(
                socket.AF_INET, (host, 0)
            ) as tcp:
                proc = self.child(
                    "-t3", "-b2", b"UNIX-CONNECT:" + path,
                    f"TCP4:{host}:{tcp.getsockname()[1]}",
                )
                with local.accept()[0] as left, tcp.accept()[0] as right:
                    left.settimeout(5)
                    right.settimeout(5)
                    left.sendall(b"\xff\x00\x01")
                    left.shutdown(socket.SHUT_WR)
                    with right.makefile("rb") as incoming:
                        self.assertEqual(incoming.read(), b"\xff\x00\x01")
                    right.sendall(b"reply")
                    right.shutdown(socket.SHUT_WR)
                    with left.makefile("rb") as incoming:
                        self.assertEqual(incoming.read(), b"reply")
                    self.assertEqual(proc.wait(timeout=5), 0)

    def test_raw_pty(self):
        with tempfile.TemporaryDirectory(dir=".") as work:
            link = Path(work) / "terminal"
            path = str(Path(work) / "socket")
            with listener(socket.AF_UNIX, path) as local:
                # Opening the second address establishes that link exists.
                proc = self.child("-u", f"PTY,link={link},rawer,readbytes=4", "UNIX:" + path)
                with local.accept()[0] as peer, link.open("wb", buffering=0) as tty:
                    peer.settimeout(5)
                    tty.write(b"\x03\r\xff\x00")
                    with peer.makefile("rb") as incoming:
                        self.assertEqual(incoming.read(), b"\x03\r\xff\x00")
                    self.assertEqual(proc.wait(timeout=5), 0)
                    self.assertFalse(link.is_symlink())


if __name__ == "__main__":
    unittest.main()
