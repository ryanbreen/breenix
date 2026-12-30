#!/usr/bin/env python3
"""A cable for forward.py on a machine of QEMU's, next to the network for its login.

QEMU's own network answers whatever TCP it sees, so it is not to see the cable. Named
in BREENIX_QEMU_PRE_EXEC_GATE, this runs before QEMU: it takes the two apart, starts a
switch between them and the machine, and becomes QEMU. forward.py is let in at the port
in FIREWALL_CABLE, 22909 without it.
"""
import os
import selectors
import socket
import struct
import sys
import tempfile
import time

# What QEMU's network gives its own hosts: its addresses of IPv4 and of IPv6 follow.
LOGIN = (b"\x52\x55", b"\x52\x56")


def switch(paths, port):
    def join(path):
        end = time.monotonic() + 30
        while True:
            sock = socket.socket(socket.AF_UNIX)
            try:
                sock.connect(path)
                return sock
            except OSError:
                sock.close()
                if time.monotonic() > end:
                    sys.exit("QEMU does not take the cable")
                time.sleep(0.05)

    machine, login = map(join, paths)
    door = socket.create_server(("127.0.0.1", port))
    wait, held, lab = selectors.DefaultSelector(), {machine: b"", login: b""}, None
    for sock in (machine, login, door):
        wait.register(sock, selectors.EVENT_READ)

    def leave():
        nonlocal lab
        wait.unregister(lab)
        lab.close()
        lab = None

    while True:
        for key, _ in wait.select():
            sock = key.fileobj
            if sock is door:
                if lab:
                    leave()
                lab = door.accept()[0]
                held[lab] = b""
                wait.register(lab, selectors.EVENT_READ)
                continue
            try:
                data = sock.recv(1 << 16)
            except OSError:
                data = b""
            if not data and sock is lab:
                leave()
                continue
            if not data:
                return
            held[sock] += data
            while len(held[sock]) >= 4:
                size = 4 + struct.unpack(">I", held[sock][:4])[0]
                if len(held[sock]) < size:
                    break
                frame, held[sock] = held[sock][:size], held[sock][size:]
                if sock is not machine:
                    machine.sendall(frame)
                    continue
                to_login = frame[4:6] in LOGIN
                if to_login or frame[4] & 1:
                    login.sendall(frame)
                if lab and not to_login:
                    try:
                        lab.sendall(frame)
                    except OSError:
                        pass


def main():
    argv = sys.argv[1:]
    at = next(at for at, word in enumerate(argv) if word.startswith("user,id=net0"))
    folder = tempfile.mkdtemp(prefix="cable-")
    paths = [os.path.join(folder, name) for name in ("machine", "login")]
    if os.fork() == 0:
        os.setsid()
        try:
            switch(paths, int(os.environ.get("FIREWALL_CABLE", 22909)))
        finally:
            for path in paths:
                if os.path.exists(path):
                    os.unlink(path)
            os.rmdir(folder)
            os._exit(0)
    ends = ["stream,id=%s,server=on,addr.type=unix,addr.path=%s" % end for end in zip(("net0", "login"), paths)]
    argv[at:at + 1] = [ends[0], "-netdev", argv[at].replace("id=net0", "id=user", 1), "-netdev", ends[1],
                       "-netdev", "hubport,id=user-end,hubid=1,netdev=user",
                       "-netdev", "hubport,id=login-end,hubid=1,netdev=login"]
    os.execvp(argv[0], argv)


if __name__ == "__main__":
    main()
