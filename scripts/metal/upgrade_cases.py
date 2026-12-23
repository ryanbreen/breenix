"""Remote-upgrade case assertions; inputs are retained receipts from actual installs.

No console prompt, staged slot, or unexecuted command substitutes for S21's probe.
"""


def probe(receipt, generation):
    if (receipt.get('generation') != generation or not receipt.get('authenticated')
            or not receipt.get('strictHostKey') or not receipt.get('servicesStarted')
            or not 0 <= receipt.get('completedAt', 0) - receipt.get('powerOn', 0) <= 600
            or receipt.get('completedAt', 0) <= receipt.get('powerOn', 0)):
        raise ValueError('S21 needs strict operator SSH and started services within 600 s of power-on')


def upgrade(result, baseline):
    if result.get('outcome') != 'verified':
        raise ValueError('install-persistent did not verify the upgrade')
    if result.get('toolsCommit') != baseline['commit']:
        raise ValueError('upgrade used different metal tools')
    receipt = result.get('verification', {})
    if receipt.get('fingerprint') != baseline['fingerprint']:
        raise ValueError('S21 probe observed a changed host key')
    probe(receipt, result['candidateGeneration'])
    for state in result.get('observations', []):
        if any(state.get(k) != baseline[k] for k in ('fingerprint', 'rootSentinel', 'homeSentinel')):
            raise ValueError('upgrade changed host key or persistent sentinels')
    if not result.get('observations'):
        raise ValueError('missing before/after machine-data observations')


def generations(proof, reclamation=False):
    names = ('reclamation', 'directory-aliases') if reclamation else ('enospc', 'io', 'interruption', 'paired-rollback')
    for name in names:
        if proof.get(name, {}).get('exit') != 0 or not proof[name].get('executed'):
            raise ValueError('missing executed generation proof: ' + name)


def breenfs_pair(cycle, commit, first, second):
    """Score the paired S21 receipts for successive BreenFS upgrades."""
    from metal_migration import BOOT_ID, COMMIT, RECORDED_RETURN, TWO_UPGRADES, verify_mounts

    if cycle.get('closed') != RECORDED_RETURN or not COMMIT.fullmatch(commit):
        raise ValueError('two-upgrades needs the closed migration and a pinned tools commit')
    last = cycle['closed']
    generation = cycle['userland']
    fingerprint = None
    upgrades = []
    for result in (first, second):
        install = result.get('install', '')
        receipt = result.get('verification') or {}
        boot = receipt.get('boot', '')
        if (not BOOT_ID.fullmatch(install) or not BOOT_ID.fullmatch(boot) or not last < install < boot
                or result.get('toolsCommit') != commit or result.get('outcome') != 'verified'
                or result.get('rollback') or result.get('previousGeneration') != generation
                or result.get('candidateGeneration') != install
                or receipt.get('exit') != 0 or receipt.get('passed') is not True
                or receipt.get('homeReadable') is not True or not receipt.get('fingerprint')
                or (fingerprint is not None and fingerprint != receipt['fingerprint'])):
            raise ValueError('two-upgrades needs distinct, successful, consecutive BreenFS upgrades')
        probe(receipt, install)
        verify_mounts(receipt.get('mounts', ''), 'BreenFS upgrade')
        fingerprint = receipt['fingerprint']
        upgrades.append(dict(install=install, verification=boot, generation=install, previous=generation))
        last, generation = boot, install
    return dict(milestone='filesystem/ext2-retired', boot=last, commit=commit, toolsCommit=commit,
                migration=cycle['closed'], upgrades=upgrades,
                cases=[dict(id=TWO_UPGRADES, result='PASS', ms=0)],
                cleanup=True, consoleGaps=[])
