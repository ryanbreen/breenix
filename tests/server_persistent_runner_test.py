"""Host replays for the persistent server cases. No lab access."""
import contextlib
import io
import json
from pathlib import Path
import runpy
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

TOOLS = Path(__file__).resolve().parents[1] / 'scripts/metal'
reboot = runpy.run_path(str(TOOLS / 'server_reboot.py'))
resting = runpy.run_path(str(TOOLS / 'server_resting.py'))


class RunnerTest(unittest.TestCase):
    def test_shutdown_to_selection(self):
        old = ''.join(f'[shutdown] {m} breenfs generation={g} result=committed\r\n'
                      for m, g in [('home', 25), ('root', 18)])
        new = ''.join(f'[breenfs] mount={m} selected={g} repair=0 replay=0 records=0\r\n'
                      for m, g in [('root', 18), ('home', 25)])
        check = reboot['check_transition']
        def verify(a, b):
            check(dict(beforeSerial=a, afterSerial=b, generationsBefore=dict(root=17, home=23),
                       generationsAfter=dict(root=20, home=28)))
        verify(old, new)
        for bad in (new.replace('=18', '=19'), new.replace('repair=0', 'repair=1'),
                    new.replace('replay=0 records=0', 'replay=1 records=2'), new + new):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                verify(old, bad)
        for bad in (old.replace('committed', 'failed errno=5', 1),
                    old + '[shutdown] home breenfs failed read-only; uncommitted changes may be lost\n'):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                verify(bad, new)

    def test_writable_mounts(self):
        # E-reboot.log, 20261214T073458Z-metal. The log records the
        # failures, not the proc payload. Reconstruct the producer's fields.
        check = reboot['writable_mounts']
        ext2 = 'root mounted=dirty\nhome mounted=dirty\n'
        check(ext2)
        rows = ''.join(f'{mount} breenfs durable_generation={generation} dirty_bytes=0 read_only=0 '
                       'last_scrub_generation=0 last_scrub_errors=0 free_blocks=30 pending_blocks=0 '
                       'journal_unpublished=0 reserve_blocks=1 charged_blocks=0 service_blocks=0 single_root=0\r\n'
                       for mount, generation in [('root', 17), ('home', 23)])
        self.assertEqual(check(rows), {'root': 17, 'home': 23})
        for bad in (ext2.replace('dirty', 'clean', 1), rows.replace('read_only=0', 'read_only=1', 1),
                    rows.replace('journal_unpublished=0', 'journal_unpublished=1'),
                    rows.replace('=23 ', '=unknown '), rows.splitlines()[0], rows + ext2):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                check(bad)

    def replay(self, joined, closed):
        # R-resting.log. Replay both possible enqueue times around the
        # cancellation at 122 s. The log itself contains no queue timestamp.
        source, test = '20261214T080521Z-metal', '20261214T080758Z-metal'
        args = SimpleNamespace(boot=source, branch='candidate', sha='a' * 40)
        run = dict(bootedCommit=args.sha, toolsCommit=args.sha, mode='persistent',
                   evidenceEligible=True, resting=True)
        now = [1000.]
        lab = Mock(current=source)
        lab.launch.side_effect = [test, ValueError('previous unavailable')]
        lab.lease.side_effect = lambda: dict(id=source, kind='persistent', queue=(
            [dict(id='other', enqueued=990), dict(id=test, enqueued=joined)]
            if joined <= now[0] < closed and not stop.called else []))
        lab.ended.side_effect = lambda boot: now[0] >= closed
        lab.events.side_effect = lambda boot: (
            [dict(event='lease-claimed', t=closed + 1)] if boot == test else
            [dict(event='slot-boot', entry='current'),
             dict(event='requested-shutdown', action='poweroff', t=closed - 1),
             dict(event='closed', t=closed)])
        lab.read.side_effect = lambda boot, name: {
            'run.json': json.dumps(run), 'exit-status': '0',
            'serial.txt': '' if now[0] < closed else '[shutdown] home clean read-only\n[shutdown] root clean read-only',
            'preemption.json': json.dumps(dict(waiter=test, complete=True, authenticated=True, strictHostKey=True))
        }[name]
        lab.boot_id.return_value = '1-2-3'
        lab.idle.side_effect = ValueError('idle evidence unavailable')
        lab.power.side_effect = ValueError('reboot failed')
        watchdog = Mock(side_effect=ValueError('fault unavailable'))
        lab.wait = resting['Lab'].wait.__get__(lab)
        lab.queued_at = resting['Lab'].queued_at.__get__(lab)
        api = dict(runpy=runpy, __file__=str(TOOLS / 'server-suite'), Watchdog=watchdog)
        with patch.dict(resting['run'].__globals__, Lab=Mock(return_value=lab)), \
             patch('time.time', side_effect=lambda: now[0]), patch('time.monotonic', side_effect=lambda: now[0]), \
             patch('time.sleep', side_effect=lambda seconds: now.__setitem__(0, now[0] + seconds)), \
             patch('subprocess.run') as stop, \
             contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(resting['run'](api, args), 1)
        records = lab.save.call_args.args[1]
        self.assertEqual(len(records['cases']), 6)
        if closed - joined > 120:
            self.assertEqual(stop.call_args.args[0][-2:], ['stop', test])
            lab.idle.assert_not_called()
            self.assertIn('not run', records['cases'][1]['reason'])
            self.assertIn('cancelled', records['cases'][1]['reason'])
            self.assertEqual(records['cases'][1]['result'], 'FAIL')
        else:
            stop.assert_not_called()
            self.assertEqual(lab.idle.call_args.args[0], test)
        watchdog.assert_called_once()
        self.assertEqual(records['cases'][-1]['result'], 'FAIL')
        self.assertIn('no session returned', records['cases'][-1]['reason'])
        return records

    def test_delayed_queue_and_independent_cases(self):
        records = self.replay(1275., 1395.)
        self.assertEqual(records['cases'][0]['result'], 'PASS')
        self.assertEqual(records['evidence']['clean-preempt']['queuedAt'], 1275.)
        # An archived close one millisecond late must fail independently.
        receipt = records['evidence']['clean-preempt']
        receipt['events'][-1]['t'] += .001
        with self.assertRaisesRegex(ValueError, 'queued test did not cleanly preempt'):
            runpy.run_path(str(TOOLS / 'resting_cases.py'))['clean'](receipt, 'a' * 40)

    def test_close_past_queue_deadline_stays_failed(self):
        records = self.replay(1000., 1122.)
        self.assertEqual(records['cases'][0]['result'], 'FAIL')
        self.assertIn('queued test did not cleanly preempt', records['cases'][0]['reason'])


if __name__ == '__main__':
    unittest.main()
