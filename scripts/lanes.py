#!/usr/bin/env python3
"""Six permanent folders to build in, whose target folders stay warm (docs/lanes.md).

  lanes.py run --task WORDS (--branch NAME | --commit REF) -- COMMAND...
  lanes.py status
"""
import argparse
import datetime
import fcntl
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]
DIRECTORY = Path(os.environ.get('BREENIX_LANES_DIR') or Path.home() / 'Library/Caches/breenix-lanes')
LANES = range(1, 7)


def git(directory, *args, held=()):
    """Run git. `held` is the lock of the lane it works in, which git then has too."""
    return subprocess.run(['git', '-C', directory, *args], check=True, stdout=subprocess.PIPE, text=True,
                          pass_fds=held).stdout.strip()


def lock(number):
    """This lane's lock, or None while another task has it."""
    handle = (DIRECTORY / f'lane-{number}.lock').open('a')
    try:
        fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return handle
    except BlockingIOError:
        handle.close()


def alive(pid):
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False


def update(change=lambda state: None):
    """Change status.json, and drop from it the tasks that ended without saying so."""
    path = DIRECTORY / 'status.json'
    with (DIRECTORY / 'status.lock').open('a') as handle:
        fcntl.flock(handle, fcntl.LOCK_EX)
        state = json.loads(path.read_text()) if path.exists() else {
            'lanes': [{'lane': number, 'task': None, 'branch': None, 'since': None} for number in LANES], 'waiting': []}
        change(state)
        for lane in state['lanes']:
            if lane['task'] and (free := lock(lane['lane'])):
                free.close()
                lane.update(task=None, branch=None, since=now())
        state['waiting'] = [entry for entry in state['waiting'] if alive(entry['pid'])]
        temporary = path.with_suffix('.tmp')
        temporary.write_text(json.dumps(state, indent=1) + '\n')
        temporary.replace(path)
        return state


def now():
    return datetime.datetime.now(datetime.timezone.utc).isoformat(timespec='seconds')


def take(task):
    """Lock the first free lane without uncommitted work. Try until there is one."""
    waiting = {'task': task, 'since': now(), 'pid': os.getpid()}
    while True:
        for number in LANES:
            if handle := lock(number):
                folder = DIRECTORY / f'lane-{number}'
                if not (folder.exists() and git(folder, 'status', '--porcelain', held=[handle.fileno()])):
                    return number, folder, handle
                print(f'lanes: passing over {folder}, which has uncommitted work', file=sys.stderr)
                handle.close()
        print('lanes: waiting for a free lane', file=sys.stderr, flush=True)
        update(lambda state: waiting in state['waiting'] or state['waiting'].append(waiting))
        time.sleep(5)


def run(task, branch, commit, command):
    where = [branch] if branch else ['--detach', git(ROOT, 'rev-parse', '--verify', f'{commit}^{{commit}}')]
    # Python would kill the step that Ctrl-C interrupts, but not what that step started.
    signal.signal(signal.SIGINT, signal.SIG_DFL)
    number, folder, handle = take(task)
    # Each step has the lock too, so the lane stays taken if only this process is killed.
    held = [handle.fileno()]

    def taken(state):
        state['lanes'][number - 1].update(task=task, branch=branch, since=now())
        state['waiting'] = [entry for entry in state['waiting'] if entry['pid'] != os.getpid()]
    busy = sum(lane['task'] is not None for lane in update(taken)['lanes'])
    jobs = min(12, max(4, os.cpu_count() // busy))
    try:
        if not folder.exists():
            git(ROOT, 'worktree', 'add', '--quiet', '--lock', '--detach', folder, held=held)
        # git switch leaves alone each file that does not differ, so Cargo finds it unchanged.
        git(folder, 'switch', '--quiet', *where, held=held)
        os.setpriority(os.PRIO_PROCESS, 0, max(15, os.getpriority(os.PRIO_PROCESS, 0)))
        # git does not hold the pinned Rust library. An unchanged pin leaves its files alone.
        subprocess.run([folder / 'scripts/rust-fork.sh', 'sync'], check=True, stdout=sys.stderr, pass_fds=held)
        environment = {name: value for name, value in os.environ.items() if name not in (
            'CARGO_TARGET_DIR', 'CARGO_BUILD_TARGET_DIR', 'BREENIX_RUST_FORK_LIBRARY')}
        with subprocess.Popen(command, cwd=folder, env={**environment, 'CARGO_BUILD_JOBS': str(jobs)},
                              pass_fds=held) as child:
            for name in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
                signal.signal(name, lambda received, _: child.send_signal(received))
            status = child.wait()
        if branch and not git(folder, 'status', '--porcelain', held=held):
            git(folder, 'switch', '--quiet', '--detach', held=held)  # Only one checkout can have a branch.
        return status if status >= 0 else 128 - status
    finally:
        handle.close()
        update()


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    actions = parser.add_subparsers(dest='action', required=True)
    actions.add_parser('status')
    action = actions.add_parser('run')
    action.add_argument('--task', required=True)
    where = action.add_mutually_exclusive_group(required=True)
    where.add_argument('--branch')
    where.add_argument('--commit')
    action.add_argument('command', nargs='+')
    options = parser.parse_args()
    DIRECTORY.mkdir(parents=True, exist_ok=True)
    if options.action == 'status':
        print(json.dumps(update(), indent=1))
        return 0
    return run(options.task, options.branch, options.commit, options.command)


if __name__ == '__main__':
    try:
        sys.exit(main())
    except subprocess.CalledProcessError as error:
        sys.exit(f'lanes: {error}')
