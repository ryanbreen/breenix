#!/usr/bin/env python3
"""Build lanes (scripts/lanes.py): one task in a folder at a time, and no work lost."""
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]


class LanesTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.repo = Path(temporary.name).resolve() / 'repo'
        self.lanes = self.repo.parent / 'lanes'
        (self.repo / 'scripts').mkdir(parents=True)
        shutil.copy2(ROOT / 'scripts/lanes.py', self.repo / 'scripts')
        fork = self.repo / 'scripts/rust-fork.sh'
        fork.write_text('#!/bin/sh\n')
        fork.chmod(0o755)
        (self.repo / 'same').write_text('same')
        (self.repo / 'edited').write_text('one')
        self.git('init', '--quiet', '-b', 'main')
        self.git('add', '.')
        self.commit('one')
        self.git('switch', '--quiet', '-c', 'topic')
        (self.repo / 'edited').write_text('two')
        self.commit('two')
        self.git('switch', '--quiet', 'main')

    def git(self, *args):
        subprocess.run(['git', '-C', self.repo, *args], check=True)

    def commit(self, message):
        self.git('-c', 'user.name=t', '-c', 'user.email=t@example.com', 'commit', '--quiet', '-am', message)

    def start(self, *arguments):
        process = subprocess.Popen(['python3', self.repo / 'scripts/lanes.py', *arguments], text=True,
                                   env={**os.environ, 'BREENIX_LANES_DIR': str(self.lanes)}, stdout=subprocess.PIPE)
        self.addCleanup(process.stdout.close)
        return process

    def run_in(self, *arguments):
        done = self.start('run', '--task', 'test', *arguments)
        output, _ = done.communicate(timeout=60)
        self.assertEqual(done.returncode, 0)
        return output.split()

    def status(self):
        return json.loads(self.start('status').communicate(timeout=60)[0])

    def test_a_folder_has_one_task_until_its_command_ends(self):
        tasks, commands = [], []
        for number in range(1, 8):
            tasks.append(self.start('run', '--task', f'task {number}', '--commit', 'main', '--',
                                    'sh', '-c', 'echo $$ $PWD; exec sleep 100'))
            if number < 7:
                command, folder = tasks[-1].stdout.readline().split()
                self.addCleanup(subprocess.run, ['kill', command], stderr=subprocess.DEVNULL)
                self.assertEqual(folder, f'{self.lanes}/lane-{number}')
                commands.append(int(command))
        deadline = time.monotonic() + 30
        while [entry['task'] for entry in self.status()['waiting']] != ['task 7']:
            self.assertLess(time.monotonic(), deadline)
        tasks[2].send_signal(signal.SIGKILL)
        tasks[2].wait()
        self.assertEqual(self.status()['lanes'][2]['task'], 'task 3')
        os.kill(commands[2], signal.SIGTERM)
        command, folder = tasks[6].stdout.readline().split()
        self.assertEqual(folder, f'{self.lanes}/lane-3')
        status = self.status()
        self.assertEqual((status['lanes'][2]['task'], status['waiting']), ('task 7', []))
        for task in (*tasks[:2], *tasks[3:]):
            task.terminate()
            task.wait()
        self.assertEqual({lane['task'] for lane in self.status()['lanes']}, {None})

    def test_a_move_keeps_unchanged_files_and_uncommitted_work(self):
        show = ['--', 'sh', '-c', 'python3 -c "import os; print(os.stat(\'same\').st_mtime_ns)"; cat edited']
        before, after = self.run_in('--commit', 'main', *show), self.run_in('--branch', 'topic', *show)
        self.assertEqual((before[0], before[1], after[1]), (after[0], 'one', 'two'))
        self.run_in('--branch', 'topic', '--', 'sh', '-c', 'echo work > edited')
        self.assertEqual(self.run_in('--commit', 'main', '--', 'pwd'), [f'{self.lanes}/lane-2'])
        self.assertEqual((self.lanes / 'lane-1/edited').read_text(), 'work\n')


if __name__ == '__main__':
    unittest.main()
