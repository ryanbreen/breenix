#!/usr/bin/env python3
"""Answer GUI SMB stop/start requests from a QEMU serial capture."""
import argparse
import json
import os
from pathlib import Path
import runpy
import select
import shlex
import signal
import subprocess
import time

from vm_site import (QEMU_SMB_CONNECT, QEMU_SMB_INSTANCE, QEMU_SMB_LISTEN, QEMU_SMB_STATE, load_site,
                     qemu_smb_host_guard, qemu_smb_ssh_host)

ROOT = Path(__file__).resolve().parent
patterns = runpy.run_path(str(ROOT / 'metal/smb-restart'))
GUI_REQUEST = patterns['GUI_REQUEST']
REQUEST = patterns['REQUEST']
# Run inside the dedicated QEMU SMB container. Keep its flock through every
# service action and EOF recovery. The lock file is persistent and its lock
# belongs to the connection, so a disconnected owner cannot leave a stale lease.
REMOTE = '''import fcntl, re, signal, subprocess, sys
from pathlib import Path

def execute(action):
    return subprocess.run(['systemctl', action, 'smbd'],
                          stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                          stderr=subprocess.DEVNULL, timeout=30).returncode

def finish(*args):
    raise SystemExit(143)

signal.signal(signal.SIGTERM, finish)
signal.signal(signal.SIGHUP, finish)
signal.signal(signal.SIGINT, finish)
with (Path(STATE) / 'lease.lock').open('a') as lock:
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        print('busy', flush=True)
        sys.exit(1)
    if not (Path(STATE) / 'ready').is_file():
        raise SystemExit('QEMU SMB fixture has not been installed')
    stopped = False
    print('clear', flush=True)
    try:
        for line in sys.stdin:
            action = line.strip()
            restart = re.fullmatch(r'restart ([0-9]{1,20})', action)
            if restart:
                status = execute('restart')
                if status == 0:
                    marker = Path('/srv/smb/rw') / ('.restarted-' + restart[1])
                    try:
                        marker.touch(mode=0o644, exist_ok=False)
                    except OSError:
                        status = 1
            elif action in ('start', 'stop'):
                if action == 'stop':
                    stopped = True
                status = execute(action)
                if action == 'start' and status == 0:
                    stopped = False
            else:
                raise SystemExit('invalid request')
            print(status, flush=True)
    finally:
        if stopped and execute('start'):
            raise SystemExit('SMB recovery failed')
'''


class Admission:
    def __init__(self):
        host = qemu_smb_ssh_host(load_site())
        program = 'STATE = ' + repr(QEMU_SMB_STATE) + '\n' + REMOTE
        command = (qemu_smb_host_guard()
                   + f'[ "$(sudo -n incus config get {QEMU_SMB_INSTANCE} user.breenix.qemu-smb)" = 1 ]; '
                   + f'[ "$(sudo -n incus config device get {QEMU_SMB_INSTANCE} smb listen)" = {QEMU_SMB_LISTEN} ]; '
                   + f'[ "$(sudo -n incus config device get {QEMU_SMB_INSTANCE} smb connect)" = {QEMU_SMB_CONNECT} ]; '
                   + f'exec sudo -n incus exec {QEMU_SMB_INSTANCE} -- python3 -u -c '
                   + shlex.quote(program))
        self.process = subprocess.Popen(['ssh', '-S', 'none', '-o', 'BatchMode=yes',
                                         '-o', 'ServerAliveInterval=5', '-o', 'ServerAliveCountMax=3',
                                         host, command], stdin=subprocess.PIPE,
                                        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        try:
            reply = self.reply()
            if reply == 'busy':
                raise RuntimeError('QEMU SMB admission lock is already held')
            if reply != 'clear':
                raise RuntimeError('invalid QEMU SMB admission response')
        except BaseException:
            self.close()
            raise

    def reply(self):
        if not select.select([self.process.stdout], [], [], 35)[0]:
            raise RuntimeError('SMB admission response timed out')
        line = self.process.stdout.readline()
        if not line:
            raise RuntimeError('SMB admission connection closed')
        return line.strip()

    def execute(self, action):
        self.process.stdin.write(action + '\n')
        self.process.stdin.flush()
        return int(self.reply())

    def close(self):
        self.process.stdin.close()
        try:
            self.process.wait(timeout=40)
        except subprocess.TimeoutExpired:
            self.process.terminate()
            self.process.wait(timeout=5)
        finally:
            self.process.stdout.close()


def reset(admission):
    # Exercise the same transitions used by gui-apps without launching a guest.
    for action in ('stop', 'start'):
        status = admission.execute(action)
        if status:
            raise RuntimeError(f'QEMU SMB {action} failed (exit {status})')
    print('QEMU SMB admission granted and stop/start completed')


def watch(serial, admission, process=None):
    records = {'requests': []}
    path = Path(str(serial) + '.smb-restart.json')
    stopped = False
    done = False
    answered = set()

    def finish(_signum, _frame):
        nonlocal done
        done = True

    def save():
        temporary = path.with_name(path.name + '.tmp')
        temporary.write_text(json.dumps(records, indent=2) + '\n')
        temporary.replace(path)

    def execute(action):
        try:
            return admission.execute(action)
        except (OSError, ValueError, RuntimeError, subprocess.TimeoutExpired):
            return -1

    signal.signal(signal.SIGTERM, finish)
    signal.signal(signal.SIGINT, finish)
    signal.signal(signal.SIGHUP, finish)
    save()
    try:
        with serial.open('rb') as source:
            pending = b''
            while not done:
                pending += source.read()
                lines = pending.split(b'\n')
                pending = lines.pop()
                for raw in lines:
                    line = raw.decode('utf-8', errors='replace')
                    match = GUI_REQUEST.fullmatch(line)
                    request = REQUEST.fullmatch(line)
                    if not match and not request:
                        continue
                    action = match.group(1).lower() if match else 'restart'
                    seq = int(match.group(2) if match else request.group(1))
                    case = 'guskit/smb-share-gone' if match else 'smb/server-restart'
                    key = (case, seq)
                    if key in answered:
                        continue
                    answered.add(key)
                    record = dict(case=case, seq=seq, action=action, ok=False,
                                  receivedUnixNs=time.time_ns(), receivedMonotonicNs=time.monotonic_ns())
                    records['requests'].append(record)
                    save()
                    if action == 'stop':
                        stopped = True
                    record['executeBeginUnixNs'] = time.time_ns()
                    record['executeBeginMonotonicNs'] = time.monotonic_ns()
                    record['exit'] = execute(f'restart {seq}' if action == 'restart' else action)
                    record['executeEndMonotonicNs'] = time.monotonic_ns()
                    record['executeEndUnixNs'] = time.time_ns()
                    record['ok'] = record['exit'] == 0
                    if action == 'start' and record['ok']:
                        stopped = False
                    save()
                if admission.process.poll() is not None:
                    raise RuntimeError('SMB admission lost during QEMU boot')
                if process is not None and process.poll() is not None:
                    done = True
                if not done:
                    time.sleep(.2)
    finally:
        # Keep admission through the launcher's traps and QEMU shutdown.
        if process is not None and process.poll() is None:
            os.killpg(process.pid, signal.SIGTERM)
            try:
                process.wait(timeout=40)
            except subprocess.TimeoutExpired:
                os.killpg(process.pid, signal.SIGKILL)
                process.wait()
        if stopped:
            records['cleanupStartExit'] = execute('start')
        save()
    return int(records.get('cleanupStartExit', 0) != 0 or any(not r['ok'] for r in records['requests']))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='command', required=True)
    sub.add_parser('check', help='check QEMU SMB admission')
    sub.add_parser('reset', help='admit and stop/start QEMU SMB without a guest')
    for name in ('watch', 'run'):
        watcher = sub.add_parser(name)
        watcher.add_argument('--serial', type=Path, required=True)
        if name == 'run':
            watcher.add_argument('argv', nargs=argparse.REMAINDER)
    args = parser.parse_args()
    try:
        admission = Admission()
        process = None
        try:
            if args.command == 'check':
                return 0
            if args.command == 'reset':
                reset(admission)
                return 0
            if args.command == 'run':
                command = args.argv[1:] if args.argv[:1] == ['--'] else args.argv
                if not command:
                    raise ValueError('run needs a launcher command')
                args.serial.parent.mkdir(parents=True, exist_ok=True)
                args.serial.touch()
                process = subprocess.Popen(command, start_new_session=True,
                    env=dict(os.environ, BREENIX_QEMU_SMB_GUARDED='1'))
            status = watch(args.serial, admission, process)
            return status or (process.returncode if process is not None else 0)
        finally:
            admission.close()
    except (OSError, ValueError, RuntimeError, subprocess.TimeoutExpired) as error:
        parser.exit(1, f'qemu-smb-restart: {error}\n')


if __name__ == '__main__':
    raise SystemExit(main())
