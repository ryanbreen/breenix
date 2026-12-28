#!/usr/bin/env python3
"""E3-9 (docs/plans/e3-page-cache.md 11.4): a writing thread never commits.

A structure check over kernel/src/fs/breenfs/vfs.rs, beside the fixed
interleaving in tools/breenfs-host-tests/src/dirty_limit_checks.rs. The
writer's path (write, its parts, data admission, the dirty-limit admission
and the foreground wait for a publication) calls neither commit_generation
nor commit_due in the kernel build; statements under #[cfg(test)], the host's
stand-in for the absent worker thread, are left out. Admission may publish
only on the commit worker, through worker_publish, behind its is_worker
check.
"""
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / 'kernel/src/fs/breenfs/vfs.rs'
WRITER_PATH = ('write_from', 'write_part', 'write_parts', 'admit_data', 'admit', 'await_publication')
COMMITS = re.compile(r'\b(commit_generation(_up_to)?|commit_due)\s*\(')


def read_source():
    """vfs.rs and the admission methods it includes from vfs_admission.rs."""
    return SOURCE.read_text() + '\n' + SOURCE.with_name('vfs_admission.rs').read_text()


def method(source, name):
    start = re.search(rf'    (?:pub\(super\) )?fn {name}\(', source).start()
    brace = source.index('{', source.index(')', start))
    depth, end = 1, brace + 1
    while depth:
        depth += (source[end] == '{') - (source[end] == '}')
        end += 1
    return source[brace + 1:end - 1]


def kernel_lines(body):
    """The body without the statements and blocks #[cfg(test)] marks."""
    lines = body.split('\n')
    kept, index = [], 0
    while index < len(lines):
        line = lines[index]
        if line.strip() != '#[cfg(test)]':
            kept.append(line)
            index += 1
            continue
        index += 1
        depth = 0
        while index < len(lines):
            text = lines[index]
            depth += text.count('{') - text.count('}')
            index += 1
            if depth <= 0 and (text.rstrip().endswith((';', '}')) or depth < 0):
                break
    return '\n'.join(kept)


class NoInlineCommit(unittest.TestCase):
    def test_the_writer_path_never_commits(self):
        source = read_source()
        for name in WRITER_PATH:
            body = kernel_lines(method(source, name))
            calls = [match.group(0) for match in COMMITS.finditer(body)]
            self.assertEqual(calls, [], f'{name} commits in the kernel build: {calls}')

    def test_admission_publishes_only_on_the_worker(self):
        body = kernel_lines(method(read_source(), 'admit'))
        self.assertIn('let worker = self.is_worker();', body)
        calls = [line.strip() for line in body.split('\n') if 'worker_publish(' in line]
        self.assertEqual(calls, ['if self.worker_publish(cost)? {'])
        guard = body.index('if worker {')
        self.assertLess(guard, body.index('worker_publish('), 'worker_publish outside the worker branch')


if __name__ == '__main__':
    unittest.main()
