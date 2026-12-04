"""/proc/breenix/waits shows kernel addresses and every process's wait rows.

The profile kernel's wait census (DEV-255) reports kernel text bounds, saved
stack pointers, queue addresses and other processes' waits. Its read arm must
take the trace authorization, as the other cross-process tracing files do,
before it renders the report or copies it to serial.
"""
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[1]


def arm(source: str, entry: str) -> str:
    """The body of `ProcEntryType::<entry> => { ... }` in read_entry."""
    start = source.index('fn read_entry(')
    head = re.compile(r'\n\s*ProcEntryType::' + entry + r' => \{')
    match = head.search(source, start)
    if match is None:
        raise AssertionError(f'no braced {entry} arm in read_entry')
    depth = 0
    for i in range(match.end() - 1, len(source)):
        if source[i] == '{':
            depth += 1
        elif source[i] == '}':
            depth -= 1
            if depth == 0:
                return source[match.end():i]
    raise AssertionError(f'unterminated {entry} arm')


class WaitsAuthorization(unittest.TestCase):
    def test_waits_requires_trace_before_rendering_or_logging(self):
        source = (ROOT / 'kernel/src/fs/procfs/mod.rs').read_text()
        body = arm(source, 'Waits')
        guard = body.find('require(Operation::Trace)?')
        self.assertNotEqual(guard, -1, 'the waits census has no trace authorization')
        for effect in ('render_waits', 'serial_println'):
            at = body.find(effect)
            self.assertNotEqual(at, -1, effect)
            self.assertLess(guard, at, f'{effect} runs before the trace authorization')


if __name__ == '__main__':
    unittest.main()
