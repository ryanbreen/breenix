"""S20's machine-event assertions. Receipts come from the real boot loop."""
import re
import runpy
from pathlib import Path

storage = runpy.run_path(str(Path(__file__).with_name('server_reboot.py')))


def reset_storage(serial):
    old, marker, fresh = serial.rpartition('UEFI bootloader started')
    if not marker:
        raise ValueError('missing autonomous boot boundary')
    storage['clean_return'](old, fresh)

CAPTURE_GAPS = ('console-gap', 'console-gap-start', 'console-gap-end', 'capture-incomplete')

CASES = (
    ('clean-preempt', 'A queued test preempts the persistent session only after a clean shutdown'),
    ('idle-return', 'An empty test queue returns to the current persistent install without a caller boot'),
    ('one-shot', 'A one-shot previous entry leaves current as the next persistent default'),
    ('reboot-return', 'An authenticated reboot returns unaided to the current persistent install'),
    ('watchdog-return', 'A watchdog hang returns unaided to current persistent SSH within 600 seconds'),
    ('returned-ssh', 'The returned current persistent install answers one strict authenticated SSH check'),
)


def persistent(run, sha):
    if (run.get('bootedCommit'), run.get('toolsCommit'), run.get('mode'), run.get('evidenceEligible')) != (sha, sha, 'persistent', True):
        raise ValueError('persistent evidence has the wrong kernel, tools or boot kind')


PREEMPT_SECONDS = 120
PREEMPT_FAILURE = 'queued test did not cleanly preempt persistent session'


def preempted_at(events, queued):
    closed = next((e['t'] for e in events if e['event'] == 'closed'), 0)
    if not 0 < closed - queued <= PREEMPT_SECONDS:
        raise ValueError(PREEMPT_FAILURE)
    return closed


def clean(receipt, sha):
    persistent(receipt['run'], sha)
    request = receipt['preemption']
    if (request.get('waiter') != receipt['test'] or request.get('complete') is not True
            or request.get('authenticated') is not True or request.get('strictHostKey') is not True):
        raise ValueError('queued test has no authenticated preemption request')
    if receipt['exit'] != '0':
        raise ValueError('preempted session did not end normally')
    events = receipt['events']
    if not any(e['event'] == 'requested-shutdown' and e.get('action') == 'poweroff' for e in events):
        raise ValueError('preemption has no authenticated clean power-off receipt')
    storage['committed'](receipt['serial'])
    shutdown = next(e['t'] for e in events if e['event'] == 'requested-shutdown' and e.get('action') == 'poweroff')
    closed = preempted_at(events, receipt['queuedAt'])
    if not receipt['queuedAt'] < shutdown <= closed <= receipt['testClaimedAt'] or receipt['testClaimedAt'] <= shutdown:
        raise ValueError('test did not wait for the queued clean shutdown')
    if any(e['event'] in ('nmi', 'driver-error', *CAPTURE_GAPS, 'reaper') for e in events):
        raise ValueError('preemption used recovery or lost capture')


def returned(receipt, sha):
    persistent(receipt['run'], sha)
    if not receipt['run'].get('resting') or receipt['entry'] != 'current':
        raise ValueError('idle return was not the lab current-default boot')
    if receipt['boot'] == receipt['source'] or receipt['startedAt'] <= receipt['sourceEndedAt']:
        raise ValueError('idle return did not follow the completed test')
    if not receipt['authenticated'] or not receipt['strictHostKey'] or not receipt['queueEmpty']:
        raise ValueError('idle return has no empty queue and authenticated SSH proof')
    storage['clean_return'](receipt['shutdownSerial'], receipt['serial'])


def one_shot(receipt, sha):
    if receipt['onceRun'].get('toolsCommit') != sha or receipt['onceEntry'] != 'previous':
        raise ValueError('one-shot never booted previous with the candidate tools')
    if receipt['beforeSlots'] != receipt['afterSlots']:
        raise ValueError('one-shot changed the default slots')
    persistent(receipt['resetRun'], sha)
    if receipt['resetEntries'] != ['previous', 'current'] or receipt['beforeId'] == receipt['afterId']:
        raise ValueError('a reset in the same lease repeated the one-shot choice')
    storage['clean_return'](receipt['preemptSerial'], receipt['onceSerial'])
    reset_storage(receipt['resetSerial'])
    returned(receipt['returned'], sha)


def reboot(receipt, sha):
    persistent(receipt['beforeRun'], sha)
    persistent(receipt['afterRun'], sha)
    if receipt['beforeId'] == receipt['afterId'] or receipt['entry'] != 'current':
        raise ValueError('reboot did not produce a fresh current persistent boot')
    reset_storage(receipt['resetSerial'])
    names = [e['event'] for e in receipt['events']]
    if 'requested-reset-observed' not in names or 'requested-reboot-ready' not in names:
        raise ValueError('reboot did not return autonomously')
    if any(n in names for n in ('power-on', 'power-off', 'nmi', *CAPTURE_GAPS, 'driver-error')):
        raise ValueError('reboot needed host recovery or lost capture')
    if not receipt['authenticated'] or not receipt['strictHostKey']:
        raise ValueError('reboot has no authenticated SSH receipt')


def watchdog(receipt, sha):
    if receipt.get('passed') is not True or receipt.get('commit') != sha:
        raise ValueError('watchdog recovery did not pass at this commit')
    returned(receipt['returned'], sha)
    storage['clean_return'](receipt['preemptSerial'], receipt['recoveredSerial'])
    ssh = receipt['receipt']
    if ssh['case'] != 'feeder-hang' or not 0 < ssh['sshAt'] - ssh['trigger'] <= 600:
        raise ValueError('watchdog did not return unaided within S19 deadline')


def ssh(receipt, sha):
    persistent(receipt['run'], sha)
    if not re.fullmatch(r'[0-9a-f]+-[0-9a-f]+-[0-9a-f]+', receipt['bootId']):
        raise ValueError('missing returned guest boot identity')
    if (not receipt['authenticated'] or not receipt['strictHostKey']
            or receipt['lease'] != receipt['boot'] or receipt['entry'] != 'current'):
        raise ValueError('returned install has no strict authenticated SSH proof')


def validate(records, sha):
    clean(records['clean-preempt'], sha)
    returned(records['idle-return'], sha)
    one_shot(records['one-shot'], sha)
    reboot(records['reboot-return'], sha)
    watchdog(records['watchdog-return'], sha)
    ssh(records['returned-ssh'], sha)
