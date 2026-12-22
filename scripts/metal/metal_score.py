"""Score the milestones measurable by one boot shape and mode, using that boot's definition."""
import json
import re
import runpy
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from metal_persist import BREENFS_ROLES, check_layout


# The test runner names the marker each test will print before the test runs; that promise reaches no stage.
ANNOUNCEMENT = 'kernel::test_exec:'
CAPTURE_GAPS = frozenset(('console-gap', 'console-gap-start', 'console-gap-end', 'capture-incomplete'))
# Host records whose milestone differs from their suite/category name.
HOST_MILESTONES = {'users-operator.json': 'users/operator-login'}
LOGIN_WINDOW = "[bwm] Discovered window 'Log In' (id="
TERMINAL_PROMPT = '[bwm] terminal prompt read back:'
WRITE_FENCE = '[block] write fence: '
SLOT_BOOT = re.compile(r'breenix-manager: (?:booting (?:current|previous|rescue)|live flash: trial [0-9a-f]{32}) [0-9a-f]{40}')
FENCE_RANGES = re.compile(r'(?:AHCI port [0-9]+|NVMe disk|VirtIO disk) LBA ([0-9]+-[0-9]+), ([0-9]+-[0-9]+)')

EXT2_RESCUE_STAGES = (
    dict(name='Boot manager menu read back', marker='breenix-manager: screen read back identical: '),
    dict(name='The lab answered for the rescue lease', marker='breenix-manager: row: No test boot is pending; session '),
    dict(name='Rescue slot booted', marker='breenix-manager: booting rescue '),
    dict(name='Ext2 root mounted', marker='ext2 root filesystem mounted'),
    dict(name='Root mounted from the system partition', marker='[fs] root mounted from the system partition'),
    dict(name='Hardware disks are read-only',
         marker='[block] write fence: no partition chosen; hardware disks stay read-only'),
    dict(name='Console login prompt', marker='Breenix login:'),
)


def host_milestone(name):
    suite, category = name.removesuffix('.json').split('-', 1)
    if suite == 'gt710':
        return 'metal-gt710/' + ('gpu-core' if category == 'core' else category)
    return HOST_MILESTONES.get(name, suite + '/' + category)


def boot_shape(disk):
    return {'install': 'install', 'root': 'disk-root', 'persistent': 'persistent', None: 'ramdisk'}[disk]


def measures(milestone, shape, mode):
    # Commits preceding shape metadata describe the original RAM-disk boots.
    return (shape in milestone.get('bootShapes', ['ramdisk'])
            and ('bootModes' not in milestone or mode in milestone['bootModes']))


def stages(milestone, mode, arch, *, breenfs=False, previous=False, rescue=False):
    if rescue and mode == 'persistent' and milestone['id'] == 'persistent-install':
        # The saved rescue contains a boot definition from before this lease
        # could select it. Match the format-3 read-only boot's own receipts.
        return EXT2_RESCUE_STAGES
    if breenfs and mode == 'persistent-install' and 'breenfsInstallStages' in milestone:
        return milestone['breenfsInstallStages']
    if breenfs and mode == 'persistent' and 'breenfsStages' in milestone:
        return [dict(stage, marker='breenix-manager: booting previous ')
                if previous and stage.get('marker') == 'breenix-manager: booting current ' else stage
                for stage in milestone['breenfsStages']]
    lists = milestone.get('stages', {})
    return lists.get(mode, lists.get(arch, []) if milestone.get('kernel') else [])


def breenfs_fence_matches(line, layout):
    """The sealed fence must name exactly the layout's two BreenFS ranges."""
    _, marker, ranges = line.partition(WRITE_FENCE)
    found = FENCE_RANGES.fullmatch(ranges) if marker else None
    if not found or not isinstance(layout, dict):
        return False
    try:
        if check_layout(layout)['version'] not in (2, 3):
            return False
        parts = layout['partitions']
        expected = [f"{parts[role]['first']}-{parts[role]['last']}" for role in BREENFS_ROLES]
    except (ValueError, TypeError):
        return False
    return sorted(found.groups()) == sorted(expected)


def exact_breenfs_fence(lines, layout):
    """Each slot boot seals its own fence. Installer captures have no slot line."""
    started = fenced = False
    for line in lines:
        if SLOT_BOOT.fullmatch(line):
            if started != fenced:  # Missing fence, or a fence before the first slot.
                return False
            started, fenced = True, False
        elif WRITE_FENCE in line:
            if fenced or not breenfs_fence_matches(line, layout):
                return False
            fenced = True
    return fenced


def require_suite_profile(run):
    """Console bounds and GPU cases measure the shipped kernel."""
    suites = run.get('suites') or (run.get('suite') or '').split(',')
    if (run.get('mode') == 'suite' and {'console', 'gpu'}.intersection(suites)
            and run.get('build', {}).get('profile') != 'production'):
        raise ValueError('console and GPU suites require production build.profile')


def login_screen_read_back(lines):
    """Discovery gives the window ID. Only a later scanout check for that ID proves it was drawn."""
    window = None
    for line in lines:
        if '[bwm] Breenix Window Manager starting' in line:
            window = None
        elif LOGIN_WINDOW in line:
            window = re.match(r'([0-9]+), ', line.partition(LOGIN_WINDOW)[2])
        elif window and re.search(
                rf'\[bwm\] composited client frame: window {window[1]} on screen, [1-9][0-9]* pixels exact$', line):
            return True
    return False


def valid_prompt(line):
    try:
        text = json.loads(line.split(' text ', 1)[1])
        return isinstance(text, str) and text.startswith('bsh />')
    except (IndexError, ValueError):
        return False


def score(directory):
    directory = Path(directory)
    read = lambda name: json.loads((directory / name).read_text())
    run = read('run.json')
    if run.get('onlyCase') is not None:
        raise ValueError('filtered suite boots are not full-suite evidence')
    require_suite_profile(run)
    if run.get('kind') == 'fault-test' or run.get('inject') in ('xhci-reset-device', 'xhci-short-read'):
        raise ValueError('fault tests are never milestone evidence')
    if run.get('kind') == 'console-session':
        raise ValueError('operator console sessions are never scored')
    if run.get('mode') == 'tests':
        return score_tests(directory, run, read)
    definition = read('definition/docs/metal/boot-path.json')
    upgrade_parent = None
    if run.get('breenfsUpgrade') and run['mode'] == 'persistent':
        # On a rolled-back first upgrade the old slot's definition predates
        # the BreenFS upgrade scorer. Use the install's pinned boot definition.
        parent = run.get('upgradeParent')
        if parent and re.fullmatch(r'[0-9]{8}T[0-9]{6}Z-metal', parent):
            upgrade_parent = directory.parent / parent
            definition = json.loads((upgrade_parent / 'definition/docs/metal/boot-path.json').read_text())
    catalog = {stage['name']: stage for stage in read(
        'definition/tools/breenix-runs/Sources/BreenixRuns/Resources/boot-stages-x86_64.json')['stages']}
    shape = boot_shape(run.get('disk'))
    lines = (directory / 'serial.txt').read_text().splitlines()
    events = {json.loads(line)['event'] for line in (directory / 'events.jsonl').read_text().splitlines()}
    host = {'console-ready': 'console-ready', 'power-on': 'power-on', 'firmware-text': 'firmware-text',
            'post': 'post-code', 'image-complete': 'image-complete', 'handoff': 'handoff'}
    retired = run.get('ext2Reclaimed')
    breenfs = bool(run.get('breenfsUpgrade') or retired)
    rescue = run.get('entry') == 'rescue'
    results = {}
    for milestone in definition['milestones']:
        if milestone.get('stub') or not measures(milestone, shape, run['mode']):
            continue
        listed = stages(milestone, run['mode'], definition['gateArch'], breenfs=breenfs,
                        previous=bool(retired and run.get('entry') == 'previous'),
                        rescue=rescue)
        if not listed:
            continue
        install_stages = listed is milestone.get('breenfsInstallStages')
        persistent_stages = breenfs and not rescue and run['mode'] == 'persistent' and milestone.get('breenfsStages')
        fence_matches = True
        if install_stages or persistent_stages:
            layout = run.get('persistentLayout')
            request = directory if install_stages else None
            if persistent_stages and not retired and 'persistentLayout' not in run:
                # Older S21 captures pin the same layout in their install request.
                request = upgrade_parent
            if request is not None:
                try:
                    layout = json.loads((request / 'persist.json').read_text()).get('layout')
                except (OSError, ValueError, AttributeError):
                    layout = None
            fence_matches = exact_breenfs_fence(lines, layout) and (not retired or layout['version'] == 3)
        cursor, reached = 0, 0
        for stage in listed:
            spec = catalog[stage] if isinstance(stage, str) else stage
            if 'host' in spec:
                reached += host[spec['host']] in events
                continue
            if spec['marker'] == WRITE_FENCE and not fence_matches:
                break
            alternatives = spec['marker'].split('|')
            match = spec.get('match', 'contains')
            for index in range(cursor, len(lines)):
                if (lines[index] in alternatives if match == 'line'
                        else any(lines[index].startswith(marker) for marker in alternatives) if match == 'prefix'
                        else any(marker in lines[index] for marker in alternatives)):
                    reached += 1
                    cursor = index + 1
                    break
        results[milestone['id']] = {'reached': reached, 'total': len(listed), 'passed': reached == len(listed)}
        if run['mode'] == 'default' and milestone['id'] == 'desktop':
            markers = {stage.get('marker') for stage in listed if isinstance(stage, dict)}
            if any(re.search(r'\[bwm\] (?:first frame|desktop fill|terminal prompt|client frame) check FAILED:', line)
                   for line in lines):
                results[milestone['id']].update(passed=False, reason='desktop startup self-check failed')
            elif LOGIN_WINDOW in markers and not login_screen_read_back(lines):
                results[milestone['id']].update(passed=False, reason='no login screen readback')
            elif TERMINAL_PROMPT in markers:
                # Retained boots pin the desktop definition they ran.
                prompts = [line for line in lines if TERMINAL_PROMPT in line]
                if not prompts or not all(valid_prompt(line) for line in prompts):
                    results[milestone['id']].update(passed=False, reason='no terminal prompt evidence')
    # Host-driven cases are captured while the persistent boot holds its lease, then
    # scored again from the completed capture without rerunning them. Each measured
    # category's records are server-<category>.json, or users-operator.json for the
    # users suite's host-run category, beside its transcript.
    found = sorted(directory.glob('server-*.json')) + sorted(directory.glob('users-operator.json')) + sorted(directory.glob('gt710-*.json'))
    if (((run.get('suite') in ('console', 'gpu') and run.get('mode') == 'suite')
             or (run.get('mode') == 'probe' and not run.get('gt710Category')))
            and run.get('platform') == 'metal' and run.get('evidenceEligible') is True
            and not run.get('watch') and run.get('build', {}).get('profile') == 'production'
            and (directory / 'ended').exists()):
        try:
            native = runpy.run_path(str(directory / 'definition/scripts/metal/gt710-suite'))
            categories = native['capture_categories'](run) + (['memory'] if run.get('mode') == 'probe' else [])
            for category in categories:
                # gpu-core has separate diagnostic companions; a suite boot
                # alone does not measure that historical milestone.
                if category == 'core':
                    continue
                name = 'gt710-' + category + '.json'
                if not (directory / name).is_file():
                    results[host_milestone(name)] = dict(reached=0, total=len(native['CATEGORIES'][category]),
                                                        passed=False, reason='missing ' + name)
        except (OSError, ValueError, KeyError) as error:
            results['metal-gt710/startup'] = dict(reached=0, total=1, passed=False, reason=str(error))
    # A closed native BreenGL suite measures its selected step even if its host
    # receipt was lost. The driver scores startup before writing closure.
    if ('breengel' in (run.get('suites') or (run.get('suite') or '').split(',')) and run.get('platform') == 'metal'
            and run.get('evidenceEligible') is True and run.get('onlyCase') is None
            and not run.get('watch') and run.get('build', {}).get('profile') == 'production'
            and (directory / 'ended').exists()
            and (directory / 'definition/docs/gui/gt710-step-9-4.json').exists()
            and not (directory / 'gt710-breengel-full.json').exists()):
        results['metal-gt710/breengel-full'] = dict(reached=0, total=1, passed=False,
                                                  reason='missing gt710-breengel-full.json')
    if ('window-manager' in (run.get('suites') or (run.get('suite') or '').split(','))
            and run.get('platform') == 'metal' and run.get('evidenceEligible') is True
            and not run.get('watch') and (directory / 'ended').exists()
            and not (directory / 'gt710-wm-step.json').exists()):
        results['metal-gt710/wm-step'] = dict(reached=0, total=1, passed=False,
                                             reason='missing gt710-wm-step.json')
    if ('ui-testing' in (run.get('suites') or (run.get('suite') or '').split(','))
            and run.get('platform') == 'metal' and run.get('evidenceEligible') is True
            and not run.get('watch') and (directory / 'ended').exists()
            and not (directory / 'gt710-ui-step.json').exists()):
        results['metal-gt710/ui-step'] = dict(reached=0, total=1, passed=False,
                                             reason='missing gt710-ui-step.json')
    if ('gui-apps' in (run.get('suites') or (run.get('suite') or '').split(','))
            and run.get('platform') == 'metal' and run.get('evidenceEligible') is True
            and not run.get('watch') and (directory / 'ended').exists()
            and not (directory / 'gt710-apps-step.json').exists()):
        results['metal-gt710/apps-step'] = dict(reached=0, total=1, passed=False,
                                               reason='missing gt710-apps-step.json')
    for host_records in found:
        suite, category = host_records.name[:-len('.json')].split('-', 1)
        if category.endswith('-transcript'):
            continue
        milestone = host_milestone(host_records.name)
        root = directory / 'definition'
        try:
            host = runpy.run_path(str(root / ('scripts/metal/gt710-suite' if suite == 'gt710' else 'scripts/metal/server-suite')))
            records = read(host_records.name)
            if records.get('milestone') != milestone:
                raise ValueError(host_records.name + ' records another milestone')
            if suite == 'gt710' and category in ('wm-step', 'ui-step', 'apps-step'):
                selection = re.fullmatch(r'gt710-step-21-([1-7])\.json' if category == 'wm-step' else r'gt710-step-22-([1-7])\.json' if category == 'ui-step' else r'gt710-step-23-([1-8])\.json', records.get('selection', ''))
                if not selection:
                    raise ValueError('invalid WM step selection')
                sha = (directory / 'commit').read_text().strip()
                actual = host[{'wm-step': 'wm_step_capture', 'ui-step': 'ui_step_capture', 'apps-step': 'apps_step_capture'}[category]](directory, sha, int(selection[1]))
                if records != actual:
                    raise ValueError('WM results differ from retained evidence')
                results[milestone] = dict(reached=1, total=1, passed=True,
                                          reason=actual['cases'][0]['reason'])
                continue
            fatal = read('definition/docs/boot-path.json')['fatal'] + [r'KERNEL PANIC:']
            effort = 'metal.json' if suite == 'gt710' else 'path.json'
            sha = (directory / 'commit').read_text().strip() if suite == 'gt710' else run.get('bootedCommit')
            if suite == 'server' and category == 'transfer':
                # S22: the boot driver validated the retained image build.
                sha = run.get('build', {}).get('commit')
                if events & CAPTURE_GAPS:
                    raise ValueError('transfer capture has a console gap')
            if suite == 'gt710' and (not (directory / 'ended').exists()
                    or (directory / 'exit-status').read_text().strip() != '0'
                    or (directory / 'dirty').read_text().strip() != '0' or events & CAPTURE_GAPS):
                raise ValueError('GT 710 cases need a completed clean successful capture')
            if suite == 'gt710' and category.startswith('breengel-'):
                host['resources_identity'](run, 'breengel', sha)
                if records.get('boot') != run.get('id') or records.get('commit') != sha:
                    raise ValueError('GT 710 records belong to another boot or commit')
                actual = host['cases'](category, '', {'breengel': dict(
                    boot=dict(run, bootedCommit=sha), serial=host['capture_serial'](directory, 'breengel'))})
                if records.get('cases') != actual or any(row['result'] != 'PASS' for row in actual):
                    raise ValueError('BreenGL results differ from retained evidence or failed')
                results[milestone] = dict(reached=1, total=1, passed=True, reason=category + ': suite passed')
                continue
            manifest = read('definition/docs/suites/' + suite + '.json')
            reason = host['score'](manifest, read('definition/docs/efforts/' + effort), records,
                                   host['capture_serial'](directory) if suite=='gt710' else (directory / 'serial.txt').read_text(), run, sha, fatal,
                                   **({'producer': host['core_capture'](directory, sha)}
                                      if suite == 'gt710' and category == 'core' else
                                      {'producer': host['resources_capture'](directory, sha)}
                                      if suite == 'gt710' and category in ('resources', 'alpha', 'shapes', 'isolation', 'performance') else {}))
            total = len(host['CATEGORIES'][category])
            results[milestone] = dict(reached=total, total=total, passed=True, reason=reason)
        except (OSError, ValueError, KeyError, StopIteration, TypeError, AttributeError) as error:
            results[milestone] = dict(reached=0, total=1, passed=False, reason=str(error))
    return {'bootShape': shape, 'milestones': results, 'captureComplete': CAPTURE_GAPS.isdisjoint(events)}


def tests_verdict(directory, serial):
    """Use the boot commit's validator and contracts, never the deployed tools' checkout."""
    root = Path(directory) / 'definition'
    try:
        validate = runpy.run_path(str(root / 'scripts/test-report-verdict.py'))['completion']
        return validate(serial, root) or (False, 'userspace test report is incomplete')
    except (OSError, ValueError) as error:
        return False, f'test report validation failed: {error}'


def score_tests(directory, run, read):
    """A testing-kernel boot is scored as every testing boot is: each milestone of the commit's docs/boot-path.json by
    its x86_64 stage list, a stage reached when one of its marker's alternatives appears on a serial line."""
    definition = read('definition/docs/boot-path.json')
    catalog = {stage['name']: stage for stage in read(
        'definition/tools/breenix-runs/Sources/BreenixRuns/Resources/boot-stages-x86_64.json')['stages']}
    serial = (directory / 'serial.txt').read_text()
    passed, reason = tests_verdict(directory, serial)
    for pattern in definition.get('fatal', []) + ['KERNEL PANIC:']:
        if re.search(pattern, serial):
            passed, reason = False, 'fatal kernel output'
    lines = [line for line in serial.splitlines() if ANNOUNCEMENT not in line]
    events = {json.loads(line)['event'] for line in (directory / 'events.jsonl').read_text().splitlines()}
    results = {}
    for milestone in definition['milestones']:
        stages = milestone['stages'].get('x86_64', [])
        if milestone.get('stub') or not stages:
            continue
        missing = []
        for stage in stages:
            spec = catalog[stage] if isinstance(stage, str) else stage
            alternatives = spec['marker'].split('|')
            if not any(marker in line for line in lines for marker in alternatives):
                missing.append(spec['name'])
        results[milestone['id']] = {'reached': len(stages) - len(missing), 'total': len(stages),
                                    'passed': not missing, 'missing': missing}
    return {'bootShape': boot_shape(run.get('disk')), 'definition': 'docs/boot-path.json',
            'milestones': results, 'captureComplete': CAPTURE_GAPS.isdisjoint(events),
            'testReport': {'passed': passed, 'reason': reason}}


def falls_short(verdict):
    """A finished boot falls short on incomplete capture, a failed report or any missing measured stage."""
    return (not verdict.get('testReport', {}).get('passed', True)
            or not verdict['captureComplete']
            or any(not result['passed'] for result in verdict['milestones'].values()))
