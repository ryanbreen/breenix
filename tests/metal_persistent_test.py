"""The boot manager and persistent install's boot-loop side (docs/metal/README.md, "Boot manager and persistent
install"); no controller is contacted."""
from contextlib import redirect_stdout
from io import StringIO
import json
import os
from pathlib import Path
import struct
import sys
import tempfile
from types import SimpleNamespace
import subprocess
import unittest
from unittest.mock import Mock, patch
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
import metal_tools_test as existing  # noqa: E402

m = existing.m
boot = existing.boot
http = existing.load_script('metal-http')
import metal_disk  # noqa: E402
import metal_persist  # noqa: E402
import metal_score  # noqa: E402


def persistent_disk_records():
    with patch.object(uuid, 'uuid4', side_effect=[uuid.UUID(int=n) for n in range(1, 8)]):
        old = metal_persist.new_layout()
        migration = metal_persist.add_breenfs_layout(old)
    return {1: {'layout': old}, 2: {'layout': migration},
            3: {'layout': metal_persist.reclaimed_layout(migration)}}


def disk_read_result(command, record):
    """Run the tool's container-side disk lookup locally against a fixture."""
    output = StringIO()
    with patch.object(metal_persist, 'read_disk', return_value=record), \
         patch.object(sys, 'path', sys.path.copy()), redirect_stdout(output):
        exec(command, {})
    return SimpleNamespace(returncode=0, stdout=output.getvalue())


class LabAnswerTest(existing.StateTest):
    def lease(self, **fields):
        m.write_json(m.STATE / m.LEASE, dict(id='20261019T000000Z-metal', heartbeat=m.now(), **fields))

    def test_the_lease_decides_the_answer(self):
        self.lease(state='powered', kind='boot', mode='suite')
        self.assertEqual(http.manager_answer(), 'test 20261019T000000Z-metal')
        self.lease(state='powered', kind='console-session', mode='console')
        self.assertEqual(http.manager_answer(), 'test 20261019T000000Z-metal')
        self.lease(state='powered', kind='persistent', entry='previous')
        self.assertEqual(http.manager_answer(), 'persistent 20261019T000000Z-metal previous')
        self.lease(state='powered', kind='persistent', entry='current', slotAction='commit')
        self.assertEqual(http.manager_answer(), 'persistent 20261019T000000Z-metal current commit')
        for state in ('claimed', 'quarantined'):
            self.lease(state=state, kind='boot')
            self.assertEqual(http.manager_answer(), 'busy 20261019T000000Z-metal')

    def test_an_operators_power_on_becomes_a_persistent_session_only_on_the_persistent_layout(self):
        self.ready()
        with patch.object(http.subprocess, 'run', return_value=SimpleNamespace(returncode=0)) as start:
            self.assertIsNone(http.manager_answer())
            start.assert_not_called()
            metal_persist.update_disk(layout=metal_persist.new_layout())
            answer = http.manager_answer()
        kind, boot_id, entry = answer.split(' ')
        self.assertEqual((kind, entry), ('persistent', 'current'))
        lease = m.read_lease()
        self.assertEqual((lease['id'], lease['kind'], lease['state'], lease['unit']),
                         (boot_id, 'persistent', 'powered', 'metal-boot-' + boot_id))
        command = start.call_args.args[0]
        self.assertEqual(command[command.index('run'):], ['run', '--id', boot_id, '--payload', 'persistent', '--mode',
                                                          'persistent', '--adopt', '--wait', '240'])
        # A second question while the session holds the lease is answered from it.
        self.assertEqual(http.manager_answer(), f'persistent {boot_id} current')

    def test_a_failed_driver_start_leaves_no_lease(self):
        self.ready()
        metal_persist.update_disk(layout=metal_persist.new_layout())
        with patch.object(http.subprocess, 'run', return_value=SimpleNamespace(returncode=1)):
            self.assertIsNone(http.manager_answer())
        self.assertIsNone(m.read_lease())


class LayoutTest(existing.StateTest):
    def test_breenfs_layout_and_request(self):
        tools = existing.TOOLS.parents[1] / "tools/breenfs"
        subprocess.run(["cargo", "build", "--locked", "--bin", "breenfs-mkfs",
                        "--bin", "breenfs-check", "--bin", "breenfs-extract"], cwd=tools, check=True)
        original = metal_persist.new_layout()
        self.assertEqual(metal_persist.check_layout(original), original)
        layout = metal_persist.add_breenfs_layout(original)
        self.assertEqual(layout['version'], 2)
        for role in metal_persist.ROLES:
            self.assertEqual(layout['partitions'][role], original['partitions'][role])
        self.assertEqual(original['version'], 1)
        parts = layout['partitions']
        for number, role, size in ((5, 'breenfs-system', 64 << 30), (6, 'breenfs-home', 256 << 30)):
            part = parts[role]
            self.assertEqual(part['number'], number)
            self.assertEqual((part['last'] - part['first'] + 1) * 512, size)
            self.assertEqual(part['first'] % 2048, 0)
        self.assertGreater(parts['breenfs-system']['first'], parts['home']['last'])
        self.assertGreater(parts['breenfs-home']['first'], parts['breenfs-system']['last'])
        self.assertEqual(metal_persist.check_layout(layout), layout)
        import copy
        for role, field, value in (('breenfs-system', 'first', parts['home']['first']),
                                   ('breenfs-home', 'last', parts['breenfs-home']['last'] - 1),
                                   ('breenfs-home', 'number', 5),
                                   ('breenfs-system', 'guid', 'bad'),
                                   ('breenfs-system', 'type', parts['home']['type'])):
            broken = copy.deepcopy(layout)
            broken['partitions'][role][field] = value
            with self.subTest(role=role, field=field), self.assertRaises(ValueError):
                metal_persist.check_layout(broken)
        with tempfile.TemporaryDirectory() as scratch:
            mkfs = Path(__file__).resolve().parents[1] / 'tools/breenfs/target/debug/breenfs-mkfs'
            with patch.object(metal_persist.m, 'TOOLS', mkfs.parent):
                request = metal_persist.add_breenfs_request(scratch, layout)
            lines = request.finish().read_text().splitlines()
            self.assertEqual(lines[:3], ['BREENIX-PERSIST 1', 'action add-breenfs', 'expect-disk ' + layout['diskGuid']])
            partitions = [line.split() for line in lines if line.startswith('partition ')]
            self.assertEqual([int(p[1]) for p in partitions], [5, 6])
            extents = [line.split() for line in lines if line.startswith('extent ')]
            self.assertEqual({int(e[1]) for e in extents}, {5, 6})
            data = (Path(scratch) / 'persist.dat').read_bytes()
            for number, role in ((5, 'breenfs-system'), (6, 'breenfs-home')):
                part = parts[role]
                relevant = [e for e in extents if int(e[1]) == number]
                self.assertTrue(all(0 <= int(e[2]) and 0 < int(e[3]) and
                                    int(e[2]) + int(e[3]) <= part['last'] - part['first'] + 1 for e in relevant))
                candidates = []
                for slot in range(4):
                    sector = (16 + slot) * 8
                    for extent in relevant:
                        if extent[4] == 'data' and int(extent[2]) <= sector < int(extent[2]) + int(extent[3]):
                            candidate = int(extent[5]) + (sector - int(extent[2])) * 512
                            if data[candidate:candidate + 8] == b'BREENFSS':
                                generation = int.from_bytes(data[candidate + 32:candidate + 40], 'little')
                                if generation > 0 and generation % 4 == slot:
                                    candidates.append((generation, sector, extent))
                self.assertTrue(candidates)
                _, sector, superblock = max(candidates)
                self.assertEqual(superblock[4], 'data')
                offset = int(superblock[5]) + (sector - int(superblock[2])) * 512
                self.assertEqual(data[offset:offset + 8], b'BREENFSS')
                self.assertEqual(data[offset + 16:offset + 32], uuid.UUID(part['guid']).bytes)

    def test_layout_partitions_are_ordered_aligned_and_recorded_beside_the_old_root(self):
        layout = metal_persist.new_layout()
        metal_persist.check_layout(layout)
        parts = [layout['partitions'][role] for role in metal_persist.ROLES]
        self.assertEqual([part['number'] for part in parts], [1, 2, 3, 4])
        self.assertTrue(all(part['first'] % 2048 == 0 for part in parts))
        self.assertTrue(all(a['last'] < b['first'] for a, b in zip(parts, parts[1:])))
        self.assertEqual(len({layout['diskGuid'], *(part['guid'] for part in parts)}), 5)
        m.write_json(m.STATE / 'disk.json', dict(installedBy='old', bytes=4096, sha256AfterRecord='a' * 64))
        self.assertEqual(metal_persist.test_root()['installedBy'], 'old')
        metal_persist.update_disk(layout=layout)
        self.assertEqual(metal_persist.layout(), layout)
        self.assertEqual(metal_persist.read_disk()['wholeDisk']['installedBy'], 'old')
        self.assertIsNone(metal_persist.test_root())
        metal_persist.record_test_root({'installedBy': 'new'})
        self.assertEqual(metal_persist.test_root(), {'installedBy': 'new'})
        self.assertEqual(metal_persist.layout(), layout)
        broken = dict(layout, partitions=dict(layout['partitions'], home=dict(layout['partitions']['home'], first=7)))
        with self.assertRaises(ValueError):
            metal_persist.check_layout(broken)

    def test_three_large_slots_fit_and_oversized_upgrades_fail_before_request_creation(self):
        with tempfile.TemporaryDirectory() as scratch:
            slot = Path(scratch) / 'slot'
            with slot.open('wb') as stream:
                stream.truncate(262 << 20)
            layout = metal_persist.new_layout()
            metal_persist.check_slot_capacity(layout, slot, {})
            small = dict(layout, partitions=dict(layout['partitions'], esp=dict(layout['partitions']['esp'])))
            small['partitions']['esp']['last'] = small['partitions']['esp']['first'] + (512 << 20) // 512 - 1
            with patch.object(metal_persist, 'Request') as request:
                with self.assertRaisesRegex(ValueError, 'ESP cannot hold the retained and staged slots'):
                    metal_persist.upgrade_request(scratch, small, {}, slot, slot, {})
                request.assert_not_called()

    def test_intents_and_the_tests_ramdisk(self):
        guid = str(uuid.uuid4())
        self.assertEqual(metal_persist.intent('default', root=guid),
                         f'BREENIX-BOOT 2\ntarget default\nroot {guid}\n'.encode())
        self.assertIn(b'userland install-42\n', metal_persist.intent('persistent', root=guid, userland='install-42'))
        self.assertIn(b'previous-userland install-41\n', metal_persist.intent('persistent-install', root=guid,
                                                                          userland='install-42', previous_userland='install-41'))
        for invalid in ('', '../old', 'old.new', 'x' * 65):
            with self.assertRaises(ValueError):
                metal_persist.intent('persistent', userland=invalid)
        with self.assertRaises(ValueError):
            metal_persist.intent('default', root='not-a-guid')
        with tempfile.TemporaryDirectory() as scratch:
            binaries = Path(scratch) / 'tests.img'
            binaries.write_bytes(b'BXTEST\0\0' + bytes(1016))
            ramdisk = metal_persist.tests_ramdisk(Path(scratch) / 'ramdisk', 'default', guid, binaries)
            data = ramdisk.read_bytes()
        self.assertTrue(data.startswith(f'BREENIX-BOOT 2\ntarget default\nroot {guid}\ntests 4096 1024\n'.encode()))
        self.assertEqual(data[4096:], b'BXTEST\0\0' + bytes(1016))

    def test_format_3_mount_intents(self):
        a = '11111111-1111-1111-1111-111111111111'
        b = '22222222-2222-2222-2222-222222222222'
        frozen = {'system': a, 'breenfs-system': b}
        cutover = {'breenfs-system': a, 'breenfs-home': b}
        for mounts, userland, guids in (
            ([(a, '/', False), (a, '/old', False), (b, '/new', True), (b, '/shared', True), (a, '/home', False)], None, frozen),
            ([(a, '/', True), (b, '/home', True)], 'install-42', cutover),
            ([(a, '/', False), (b, '/tmp', True), (b, '/run', True)], None, frozen),
        ):
            expected = 'BREENIX-BOOT 3\ntarget persistent\n' + ''.join(
                f"mount {guid} {path} {'rw' if writable else 'ro'}\n" for guid, path, writable in mounts)
            if userland is not None:
                expected += f'userland {userland}\n'
            self.assertEqual(metal_persist.intent('persistent', mounts=mounts, userland=userland, mount_guids=guids),
                             expected.encode())
        for mounts in (
            [(a, '/', True), (b, '/home', True), (a, '/tmp', True)],
            [(a, '/home', False)], [(a, '/', False), (b, '/a/../b', False)],
            [(a, '/', False), (b, '/', False)], [],
        ):
            with self.assertRaises(ValueError):
                metal_persist.intent('persistent', mounts=mounts, mount_guids=cutover)
        with self.assertRaises(ValueError):
            metal_persist.intent('persistent', root=a, mounts=[(a, '/', False)])
        with self.assertRaises(ValueError):
            metal_persist.intent('persistent', home=b, mounts=[(a, '/', False)])

    def test_format_3_writer_requires_breenfs_roles(self):
        guids = {role: f'{i:08x}-0000-0000-0000-000000000000'
                 for i, role in enumerate(('test', 'system', 'home', 'breenfs-system', 'breenfs-home'), 1)}
        with self.assertRaises(ValueError):
            metal_persist.intent('persistent', mounts=[(guids['system'], '/', True)])
        for role, path in (('test', '/'), ('system', '/'), ('home', '/home'), ('breenfs-home', '/')):
            with self.subTest(role=role, path=path), self.assertRaises(ValueError):
                mounts = [(guids[role], path, True)]
                if path != '/':
                    mounts.insert(0, (guids['breenfs-system'], '/', True))
                metal_persist.intent('persistent', mounts=mounts, mount_guids=guids)

    def test_slot_image_carries_its_immutable_userland_identity(self):
        with tempfile.TemporaryDirectory() as scratch:
            layout = metal_persist.new_layout()
            files = dict.fromkeys(metal_persist.metal_image.ESP_FILES, Path(scratch) / 'unused')
            def assemble(output, contents, *, compact=False):
                data = contents['ramdisk'].read_bytes()
                self.assertEqual(data, metal_persist.intent('persistent', root=layout['partitions']['system']['guid'],
                    home=layout['partitions']['home']['guid'], userland='install-42'))
                return output
            with patch.object(metal_persist.metal_image, 'assemble', side_effect=assemble):
                metal_persist.slot_image(Path(scratch) / 'slot', files, layout, scratch, 'install-42')

    def test_a_format_2_request_names_the_test_root_by_its_on_disk_guid(self):
        guid = str(uuid.uuid4())
        record = b'BREENIX-STORAGE 1\nroot x 4096 ' + b'a' * 64 + b'\n'
        record += bytes(512 - len(record))
        request = metal_disk.config_2(1, 4096, guid, bytes(512), record)
        magic, action, size, partition, expected, root = metal_disk.HEADER_2.unpack(request[:metal_disk.HEADER_2.size])
        self.assertEqual((magic, action, size), (b'BREENIX-SUITE-2\0', 1, 4096))
        self.assertEqual(partition, uuid.UUID(guid).bytes_le)
        self.assertEqual(root, record)
        # The stub reads the GUID at 32 and the two records after it (scripts/metal/efi-stub/src/suite_disk.rs).
        self.assertEqual(request[32:48], uuid.UUID(guid).bytes_le)
        self.assertEqual(request[48 + 512:48 + 1024], record)
        with self.assertRaises(ValueError):
            metal_disk.config_2(2, 4096, guid, bytes(512), record)


class RequestTest(unittest.TestCase):
    def test_extents_replayed_onto_a_blank_disk_give_back_the_image(self):
        with tempfile.TemporaryDirectory() as scratch:
            scratch = Path(scratch)
            image = scratch / 'image'
            blocks = [bytes(4096), b'\1' * 4096, bytes(4096), bytes(4096), b'\2' * 100 + bytes(3996), b'\3' * 4096]
            image.write_bytes(b''.join(blocks))
            request = metal_persist.Request(scratch, 'install')
            request.extents_of(2, image, [(0, len(blocks) * 8)])
            config = request.finish()
            lines = [line for line in config.read_text().splitlines() if line.startswith('extent ')]
            # Adjacent pieces of one kind merge: blank, data, two blank, two data.
            self.assertEqual(lines, ['extent 2 0 8 zero', 'extent 2 8 8 data 0', 'extent 2 16 16 zero',
                                     'extent 2 32 16 data 4096'])
            payload = request.data.read_bytes()
            disk = bytearray(len(blocks) * 4096)
            for line in lines:
                _, _, first, count, kind, *rest = line.split(' ')
                first, count = int(first), int(count)
                if kind == 'data':
                    offset = int(rest[0])
                    disk[first * 512:(first + count) * 512] = payload[offset:offset + count * 512]
            self.assertEqual(bytes(disk), image.read_bytes())
            self.assertEqual(request.written, len(blocks) * 4096)


class DriverPersistentTest(unittest.TestCase):
    def setUp(self):
        # The driver fixture, without inheriting (and so rerunning) its own tests.
        self.fixture = existing.DriverTest()
        self.fixture.setUp()
        self.driver = self.fixture.driver

    def tearDown(self):
        self.fixture.tearDown()

    def test_replace_usr_requires_selection_safe_installer(self):
        d = self.driver
        d.args.replace_usr = True
        record = persistent_disk_records()[3]
        generation = '20261127T230258Z-metal'
        metal_persist.update_disk(layout=record['layout'],
                                  slots={'current': {'writableRoot': True, 'userland': generation}})
        build = {'writablePersistentRoot': True}
        with patch.object(d, 'prepare_replace_usr', return_value=({}, None)) as stage:
            with self.assertRaisesRegex(boot.Finish, 'preserves.*rust-current'):
                d.prepare_install(d.stage, build)
            stage.assert_not_called()
            build['replaceUsrPreservesRustSelection'] = True
            self.assertEqual(d.prepare_install(d.stage, build), ({}, None))
            stage.assert_called_once_with(d.stage, build, record['layout'], generation)

    def test_default_flash_stages_only_kernel_slots(self):
        run = existing.load_script('metal-run')
        args = run.argument_parser().parse_args(['install-persistent', '--sha', 'a' * 40])
        with patch.object(run, 'live_flash', return_value=1) as live, \
                patch.object(run, 'boot') as launch:
            self.assertEqual(run.install_persistent(args), 1)
        live.assert_called_once_with(args)
        launch.assert_not_called()
        recovery = run.argument_parser().parse_args(['install-persistent', '--recovery', '--sha', 'a' * 40])
        with patch.object(run, 'boot', return_value=1) as launch:
            self.assertEqual(run.install_persistent(recovery), 1)
        options = launch.call_args.args[0]
        self.assertTrue(options.kernel_only)
        self.assertIsNone(options.disk)

    def test_kernel_only_stages_next_with_current_userland_and_no_partition_extents(self):
        d = self.driver
        d.args.commit, d.args.kernel_only = 'a' * 40, True
        d.site = {'BOOT_URL': 'http://example.invalid/boot'}
        inputs = d.stage / 'inputs'
        inputs.mkdir(parents=True)
        manager = inputs / 'manager.efi'
        manager.write_bytes(b'manager')
        build = dict(manager=dict(sha256=boot.metal_image.sha256(manager)))
        esp = dict.fromkeys(boot.metal_image.ESP_FILES, manager)
        layout = persistent_disk_records()[3]['layout']
        current = dict(commit='b' * 40, installedBy='another-flash', userland='live-generation')
        metal_persist.update_disk(layout=layout, slots={'current': current})

        def assemble(path, files, *, compact=False):
            path.write_bytes(files['ramdisk'].read_bytes())

        with patch.object(boot.metal_image, 'extract_esp', return_value=esp), \
             patch.object(boot.metal_image, 'assemble', side_effect=assemble), \
             patch.object(boot.metal_migration, 'require_closed', return_value={'closed': 'return'}), \
             patch.object(boot.metal_migration, 'require_upgrade_next'), \
             patch.object(metal_persist, 'store_definition'), \
             patch.object(boot.metal_disk, 'stage', return_value=({}, {})) as stage:
            files, _ = d.prepare_install(inputs, build)
            stage.assert_not_called()
            self.assertEqual(set(files), {'persist.cfg', 'persist.dat'})
            request = files['persist.cfg'].read_text().splitlines()
            self.assertIn('kernel-only live-generation', request)
            self.assertFalse(any(line.startswith(('partition ', 'extent ')) for line in request))
            self.assertEqual([line.split()[1] for line in request if line.startswith('esp-file ')],
                             [r'\EFI\BREENIX\NEXT.IMG', r'\EFI\BREENIX\NEXT.TXT'])
            self.assertIn(b'userland live-generation\n', (d.stage / 'persist/next.img').read_bytes())
            self.assertEqual(d.persist['slot']['userland'], 'live-generation')
            metal_persist.update_disk(slots={'current': {'commit': current['commit']}})
            with self.assertRaisesRegex(boot.Finish, 'CURRENT.*userland'):
                d.prepare_install(inputs, build)

    def test_successful_kernel_staging_skips_scoring_and_continues_verification(self):
        d = self.driver
        d.args.mode, d.args.kernel_only = 'persistent-install', True
        definition = d.dir / 'definition/docs/metal/boot-path.json'
        definition.parent.mkdir(parents=True)
        definition.write_text('{}')
        d.create_record = d.claim = d.prepare_payload = d.preflight = Mock()
        d.do_stage = d.start_console = d.power_on = Mock()
        d.watch = Mock(side_effect=boot.Finish(m.EXIT_DONE, 'the kernel-only NEXT slot was staged'))
        d.power_off = Mock(return_value=True)
        d.cleanup = Mock()
        d.continue_verification = Mock(return_value=m.EXIT_DONE)
        with patch.object(metal_score, 'score', return_value={}) as score, \
             patch.object(metal_score, 'falls_short', return_value=True):
            status = d.run()
        score.assert_not_called()
        d.cleanup.assert_called_once_with(m.EXIT_DONE, keep_lease=True)
        d.continue_verification.assert_called_once_with()
        self.assertEqual(status, m.EXIT_DONE)

    def test_kernel_flash_can_restage_the_same_candidate_before_promotion(self):
        d = self.driver
        d.args.commit, d.args.kernel_only = 'a' * 40, True
        layout = persistent_disk_records()[3]['layout']
        current = dict(commit='b' * 40, userland='live-root')
        pending = dict(commit=d.args.commit, userland='live-root', writableRoot=True,
                       installedBy='20261016T000000Z-metal', sha256='c' * 64, size=4096)
        slots = dict(current=current, next=pending)
        metal_persist.update_disk(layout=layout, slots=slots)
        previous = m.boot_dir(pending['installedBy'])
        m.write_json(previous / 'run.json', dict(id=previous.name, mode='persistent-install',
                                               payload='image', kernelOnly=True, commit=d.args.commit))
        m.write_json(previous / 'persist.json', dict(action='upgrade', kernelOnly=True, layout=layout, slot=pending))
        m.event(previous, 'persist-written', action='upgrade', commit=d.args.commit)
        m.event(previous, 'decided', status=m.EXIT_DONE)
        m.event(previous, 'power-off', off=True)
        m.close_record(previous, m.EXIT_SHORT, 'driver')
        install = dict(writablePersistentRoot=True)
        with patch.object(boot.metal_migration, 'require_closed', return_value={'closed': 'return'}), \
             patch.object(boot.metal_image, 'extract_esp', side_effect=RuntimeError('admitted for staging')):
            with self.assertRaisesRegex(RuntimeError, 'admitted for staging'):
                d.prepare_install(d.stage, install)
            for commit, root, kernel_only in [('d' * 40, 'live-root', True),
                                               ('a' * 40, 'different-root', True),
                                               ('a' * 40, 'live-root', False)]:
                with self.subTest(commit=commit, root=root, kernel_only=kernel_only):
                    d.args.commit, d.args.kernel_only = commit, kernel_only
                    metal_persist.update_disk(slots=dict(slots, current=dict(current, userland=root)))
                    with self.assertRaisesRegex(boot.Finish, 'refuses to replace NEXT'):
                        d.prepare_install(d.stage, install)
            d.args.commit, d.args.kernel_only = 'a' * 40, True
            metal_persist.update_disk(slots=slots)
            m.event(previous, 'persistent-verification-next', verification=d.id)
            with self.assertRaisesRegex(boot.Finish, 'refuses to replace NEXT'):
                d.prepare_install(d.stage, install)

    def test_upgrade_verifier_requires_promotion_even_with_the_same_commit_and_root(self):
        d = self.driver
        d.args.mode = d.args.payload = 'persistent'
        d.args.slot_action = 'commit'
        d.args.upgrade_parent = '20261016T000000Z-metal'
        d.args.commit = 'a' * 40
        kept = m.STATE / 'persistent' / d.args.commit / 'definition'
        kept.mkdir(parents=True)
        current = dict(commit=d.args.commit, userland='live-root', installedBy='old')
        pending = dict(current, installedBy=d.args.upgrade_parent)
        metal_persist.update_disk(slots=dict(current=current, next=pending))
        booting = 'breenix-manager: booting current ' + d.args.commit
        with self.assertRaisesRegex(boot.Finish, 'did not confirm the requested slot action'):
            d.on_slot_boot(booting, 10)
        d.on_slot_line(f'breenix-manager: slot commit: current {d.args.commit}, previous {d.args.commit}', 11)
        d.on_slot_boot(booting, 12)
        self.assertIn('manager-slot', d.seen)
        self.assertEqual(metal_persist.read_disk()['slots'], dict(current=pending, previous=current))

    def test_automated_boot_stages_only_test_root_and_lets_watchdog_recovery_reach_current(self):
        d = self.driver
        layout = persistent_disk_records()[3]['layout']
        metal_persist.update_disk(layout=layout)
        inputs = d.stage / 'inputs'
        inputs.mkdir(parents=True)
        (inputs / 'ext2.img').write_bytes(bytes(1080) + b'\x53\xef' + bytes(3014))
        with patch.object(boot.metal_root, 'stage_root', return_value={}), \
             patch.object(boot.metal_root, 'console_identity', return_value='fixture'), \
             patch.object(m, 'power_token', return_value='fixture'):
            facts, files = metal_disk.stage(d.dir, inputs, d.id, 'a' * 40, {},
                                           {'ext2': {'sha256': 'b' * 64}}, mode='tests')
        magic, action, size, partition, _, _ = metal_disk.HEADER_2.unpack(files['suite-disk.cfg'].read_bytes())
        test_root = layout['partitions']['test']['guid']
        self.assertEqual((magic, action, size, partition), (metal_disk.MAGIC_2, 1, 4096, uuid.UUID(test_root).bytes_le))
        self.assertEqual(facts['partition'], test_root)
        self.assertEqual(set(files), {'suite-disk.cfg', 'suite-root.img'})
        # DEV-387: unlike the tests boot above, the fault boot stages no partition. Its recovery
        # boots writable CURRENT, as panic-reset's next session does, so the closed migration's
        # BreenFS layout reaches the machine checks. An unfinished migration, or a layout whose
        # CURRENT is not that BreenFS root, is still refused before power.
        records = persistent_disk_records()
        migration = boot.metal_migration
        returned = migration.RECORDED_RETURN
        cycle = dict(layout=records[2]['layout'], boots=dict.fromkeys(migration.PHASES, returned))
        cases = [('closed BreenFS', records[3]['layout'], returned, True),
                 ('unfinished migration', records[3]['layout'], None, False),
                 ('migration layout', records[2]['layout'], returned, False),
                 ('ext2 layout', records[1]['layout'], returned, False)]
        for fault in boot.WATCHDOG_FAULTS:
            for name, recorded, closure, admitted in cases:
                with self.subTest(fault=fault, layout=name):
                    metal_persist.update_disk(layout=recorded, ext2Reclaimed=dict(migration=returned))
                    m.write_json(m.STATE / 'persistent-migration.json', dict(cycle, closed=closure))
                    d.args.inject = fault
                    with patch.object(m, 'machine_checks', return_value=([], {'power': 'Off'})) as checks, \
                         patch.object(m, 'failed_checks', return_value=[]), \
                         patch.object(migration, 'require_closed', wraps=migration.require_closed) as closed:
                        if admitted:
                            d.preflight()
                            checks.assert_called_once()
                            closed.assert_called_once_with(recorded)
                        else:
                            with self.assertRaisesRegex(boot.Finish, 'watchdog.*persistent'):
                                d.preflight()
                            checks.assert_not_called()

    def test_install_and_slot_intents_use_the_recorded_layout(self):
        d = self.driver
        d.args.commit = 'a' * 40
        d.site = {'BOOT_URL': 'http://example.invalid/boot'}
        d.phase = d.event = Mock()
        inputs = d.dir / 'inputs'
        inputs.mkdir()
        manager = inputs / 'manager.efi'
        manager.write_bytes(b'manager')
        build = dict(manager=dict(sha256=boot.metal_image.sha256(manager)))
        esp = dict.fromkeys(boot.metal_image.ESP_FILES, manager)
        def assemble(path, files, *, compact=False):
            path.write_bytes(files['ramdisk'].read_bytes())
            return path
        for version, record in persistent_disk_records().items():
            if version == 2:
                continue
            with self.subTest(version=version), \
                 patch.object(boot.metal_image, 'extract_esp', return_value=esp), \
                 patch.object(boot.metal_image, 'assemble', side_effect=assemble), \
                 patch.object(boot.metal_disk, 'stage', return_value=({}, {})), \
                 patch.object(boot.metal_root, 'operator_account', return_value='fixture'), \
                 patch.object(boot.metal_migration, 'require_closed', return_value={'closed': 'return'}), \
                 patch.object(boot.metal_migration, 'require_upgrade_next'), \
                 patch.object(metal_persist, 'store_definition'):
                layout = record['layout']
                metal_persist.update_disk(**record)
                files, _ = d.prepare_install(inputs, build)
                install = files['ramdisk'].read_text().splitlines()
                slot = (d.stage / 'persist/next.img').read_text().splitlines()
                parts = layout['partitions']
                test = parts['test']['guid']
                if version == 1:
                    system, home = (parts[role]['guid'] for role in ('system', 'home'))
                    self.assertEqual(install, ['BREENIX-BOOT 2', 'target persistent-install',
                                              'root ' + test, 'home ' + system, 'userland ' + d.id])
                    self.assertEqual(slot, ['BREENIX-BOOT 2', 'target persistent', 'root ' + system,
                                           'home ' + home, 'userland ' + d.id])
                else:
                    system, home = (parts[role]['guid'] for role in ('breenfs-system', 'breenfs-home'))
                    self.assertEqual(install, ['BREENIX-BOOT 3', 'target persistent-install', f'mount {test} / ro',
                                              f'mount {system} /migrate/system rw', f'mount {home} /migrate/home rw',
                                              'userland ' + d.id])
                    self.assertEqual(slot, ['BREENIX-BOOT 3', 'target persistent', f'mount {system} / rw',
                                           f'mount {home} /home rw', 'userland ' + d.id])

    def test_power_on_skips_the_override_on_the_persistent_layout(self):
        d = self.driver
        self.fixture.ready()
        m.claim_lease({'id': d.id, 'pid': os.getpid()}, wait=False)
        metal_persist.update_disk(layout=metal_persist.new_layout())
        with patch.object(m, 'rf', return_value={'startedAt': 105}) as rf, patch.object(m, 'rf_get') as rf_get:
            d.power_on()
        self.assertEqual([call.args[0] for call in rf.call_args_list], ['POST'])
        self.assertEqual(rf.call_args.args[2], {'ResetType': 'On'})
        rf_get.assert_not_called()

    def test_slot_lines_move_the_recorded_slots(self):
        d = self.driver
        current, nxt, previous = 'c' * 40, 'a' * 40, 'b' * 40
        # The first commit after the one-time install has no previous kernel to keep.
        metal_persist.update_disk(slots={'next': {'commit': previous}})
        d.on_slot_line(f'breenix-manager: slot commit: current {previous}, previous empty', 0)
        self.assertEqual(metal_persist.read_disk()['slots'], {'current': {'commit': previous}})
        metal_persist.update_disk(slots={'current': {'commit': previous}, 'next': {'commit': nxt}})
        d.on_slot_line(f'breenix-manager: slot commit: current {nxt}, previous {previous}', 1)
        slots = metal_persist.read_disk()['slots']
        self.assertEqual((slots['current']['commit'], slots['previous']['commit']), (nxt, previous))
        self.assertNotIn('next', slots)
        d.on_slot_line(f'breenix-manager: slot rollback: current {previous}, previous {nxt}', 2)
        slots = metal_persist.read_disk()['slots']
        self.assertEqual((slots['current']['commit'], slots['previous']['commit']), (previous, nxt))
        with self.assertRaises(boot.Finish):
            d.on_slot_line(f'breenix-manager: slot rollback: current {current}, previous {nxt}', 3)

    def test_successful_rollback_is_consumed_and_repeated_confirmation_does_not_swap_again(self):
        d = self.driver
        d.args.payload = 'persistent'
        a, b = 'a' * 40, 'b' * 40
        metal_persist.update_disk(slots={'current': {'commit': a}, 'previous': {'commit': b}})
        m.write_json(m.STATE / m.LEASE, dict(id=d.id, state='powered', kind='persistent',
                                            entry='current', slotAction='rollback'))
        line = f'breenix-manager: slot rollback: current {b}, previous {a}'
        d.on_slot_line(line, 1)
        self.assertEqual(http.manager_answer(), f'persistent {d.id} current')
        d.on_slot_line(line, 2)
        self.assertEqual(metal_persist.read_disk()['slots']['current']['commit'], b)
        self.assertIsNone(m.read_lease()['slotAction'])

    def test_actual_previous_slot_changes_the_attributed_commit_and_definition(self):
        d = self.driver
        d.args.payload = 'persistent'
        a, b = 'a' * 40, 'b' * 40
        d.args.commit = a
        metal_persist.update_disk(slots={'current': {'commit': a}, 'previous': {'commit': b}})
        source = m.STATE / 'persistent' / b / 'definition'
        source.mkdir(parents=True)
        (source / 'identity').write_text(b)
        (d.dir / 'definition').mkdir(exist_ok=True)
        with patch.object(d, 'load_definition') as load:
            d.on_slot_boot(f'breenix-manager: booting previous {b}', 1)
            load.assert_called_once()
        self.assertEqual((d.dir / 'commit').read_text(), b + '\n')
        self.assertEqual((d.dir / 'definition/identity').read_text(), b)
        self.assertEqual(m.read_json(d.dir / 'run.json')['bootedCommit'], b)
        self.assertIn('manager-slot', d.seen)
        with self.assertRaises(boot.Finish):
            d.on_slot_boot(f'breenix-manager: booting current {b}', 2)

    def test_verify_boot_after_a_promotion_keeps_stages_printed_before_the_reload(self):
        # T1 (DEV-385(3)(iv)): the boot is planned with the pre-promotion CURRENT. The slot line
        # reloads the promoted commit's definition after the manager's screen readback printed,
        # and the manager prints that stage once per boot.
        d = self.driver
        d.args.mode = d.args.payload = 'persistent'
        d.args.verify = True
        old, new = 'a' * 40, 'b' * 40
        d.args.commit = old
        (m.STATE / 'persistent' / new / 'definition').mkdir(parents=True)
        (d.dir / 'definition').mkdir(exist_ok=True)
        metal_persist.update_disk(slots={'current': {'commit': new}})
        screen = ('breenix-manager: screen read back identical', 'contains')
        ready = ('bsshd: listening', 'contains')

        def load():
            d.required_stages = [[screen, ready]]

        with patch.object(d, 'load_definition', side_effect=load):
            load()
            d.on_line('breenix-manager: started: firmware fixture revision 1', observed_at=101)
            d.on_line('breenix-manager: screen read back identical: 25 rows, 2000 glyph cells match the font',
                      observed_at=102)
            d.on_line('breenix-manager: booting current ' + new, observed_at=103)
            # Once the slot's definition is chosen no reload can follow, so later lines are not kept.
            self.assertEqual(d.stage_lines, [])
            d.on_line('[init] log boot-id=1-2-3', observed_at=104)
        self.assertEqual(d.args.commit, new)
        self.assertEqual(d.required_stages, [[ready]])
        self.assertEqual(d.stage_lines, [])

    def test_migration_boot_matches_the_staged_slot_commit_and_role(self):
        d = self.driver
        d.args.payload = 'persistent'
        cycle, staged = 'a' * 40, 'b' * 40
        d.migration = {'commit': cycle}
        for commit in (cycle, staged):
            (m.STATE / 'persistent' / commit / 'definition').mkdir(parents=True)

        for phase, entry, kind, wrong_kind in (
            ('rescue', 'previous', 'rescue', 'cutover'),
            ('return', 'current', 'cutover', 'rescue'),
        ):
            d.migration_phase = phase
            for recorded, role, booted, refusal in (
                (cycle, kind, cycle, None),
                (staged, kind, staged, None),
                (cycle, wrong_kind, cycle, boot.BootManagerAbort),
                (staged, kind, cycle, boot.Finish),
            ):
                with self.subTest(phase=phase, recorded=recorded, role=role, booted=booted):
                    d.args.commit = recorded
                    d.seen.discard('manager-slot')
                    run = d.dir / 'run.json'
                    m.write_json(run, {})
                    metal_persist.update_disk(slots={entry: {'commit': recorded, 'migration': role}})
                    line = f'breenix-manager: booting {entry} {booted}'
                    if refusal:
                        with self.assertRaises(refusal):
                            d.on_slot_boot(line, 0)
                        self.assertEqual(m.read_json(run), {})
                        self.assertNotIn('manager-slot', d.seen)
                    else:
                        d.on_slot_boot(line, 0)
                        self.assertEqual(m.read_json(run), {'entry': entry, 'bootedCommit': recorded})
                        self.assertIn('manager-slot', d.seen)

    def test_rescue_retry_boots_previous_without_promoting_again(self):
        d = self.driver
        d.args.payload = 'persistent'
        d.args.entry, d.args.slot_action = 'previous', 'commit'
        d.migration_phase = 'rescue'
        staged = 'a' * 40
        cutover = '20261121T100000Z-metal'
        d.migration = {'boots': {'cutover': cutover}}
        m.write_json(m.boot_dir(cutover) / 'run.json', {'commit': staged})
        (m.STATE / 'persistent' / staged / 'definition').mkdir(parents=True)
        metal_persist.update_disk(layout=metal_persist.add_breenfs_layout(metal_persist.new_layout()),
                                  slots={'current': {'commit': staged, 'migration': 'cutover'},
                                         'previous': {'commit': staged, 'migration': 'rescue'}})
        m.write_json(m.STATE / m.LEASE, dict(id=d.id, state='claimed', kind='persistent',
                                            entry='previous', slotAction='commit'))
        d.prepare_persistent()
        self.assertIsNone(m.read_lease()['slotAction'])
        self.assertEqual(d.args.commit, staged)
        d.on_manager_line(f'breenix-manager: lab answered: persistent {d.id} previous', 0, 0)
        self.assertTrue(d.migration_answer)

    def test_explicit_rescue_lease_records_the_archived_slot_and_refuses_it_after_reclaim(self):
        d = self.driver
        d.args.payload, d.args.mode, d.args.entry = 'persistent', 'persistent', 'rescue'
        d.args.verify = True
        rescue, current = 'a' * 40, 'b' * 40
        layout = metal_persist.add_breenfs_layout(metal_persist.new_layout())
        slots = {'rescue': {'commit': rescue, 'migration': 'rescue'}, 'current': {'commit': current}}
        metal_persist.update_disk(layout=layout, slots=slots)
        (m.STATE / 'persistent' / rescue / 'definition').mkdir(parents=True)
        d.prepare_persistent()
        self.assertEqual(d.args.commit, rescue)
        with self.assertRaises(boot.BootManagerAbort):
            d.on_slot_boot(f'breenix-manager: booting current {current}', 0)
        d.on_slot_boot(f'breenix-manager: booting rescue {rescue}', 0)
        self.assertEqual(m.read_json(d.dir / 'run.json')['entry'], 'rescue')
        metal_persist.update_disk(layout=metal_persist.reclaimed_layout(layout),
                                  ext2Reclaimed={'boot': '20261121T190000Z-metal'})
        with self.assertRaises(boot.Finish):
            d.prepare_persistent()

    def test_rescue_verification_requires_the_read_only_fence_and_login(self):
        definition = json.loads((Path(__file__).resolve().parents[1] / 'docs/metal/boot-path.json').read_text())
        milestone = next(row for row in definition['milestones'] if row['id'] == 'persistent-install')
        stages = metal_score.stages(milestone, 'persistent', definition['gateArch'], rescue=True)
        markers = [stage['marker'] for stage in stages]
        self.assertIn('breenix-manager: booting rescue ', markers)
        self.assertIn('[fs] root mounted from the system partition', markers)
        self.assertIn('[block] write fence: no partition chosen; hardware disks stay read-only', markers)
        self.assertEqual(markers[-1], 'Breenix login:')
        self.assertNotIn('ext2 home filesystem mounted at /home', markers)

    def test_completed_migration_releases_only_explicit_persistent_boots(self):
        d = self.driver
        migration = boot.metal_migration
        d.args.payload = 'persistent'
        cycle = dict(add='20261121T100000Z-metal', boots={phase: phase for phase in migration.PHASES[:-1]})
        migration.save(cycle)
        with patch.object(d, 'prepare_persistent') as prepare:
            with self.assertRaises(boot.Finish):
                d.prepare_payload()
            prepare.assert_not_called()
            cycle['boots']['return'] = 'return'
            migration.save(cycle)
            d.prepare_payload()
            prepare.assert_called_once()
        self.assertEqual(http.manager_answer(), f"test {cycle['add']}")
        metal_persist.update_disk(layout=metal_persist.add_breenfs_layout(metal_persist.new_layout()))
        with self.assertRaisesRegex(boot.Finish, 'require a BreenFS install intent'):
            d.prepare_install(None, None)

    def test_run_logs_in_types_each_command_at_a_fresh_prompt_and_logs_out(self):
        d = self.driver
        d.args.payload, d.args.mode, d.args.run = 'persistent', 'persistent', ['writeFile("/root/a", "1")', 'sync']
        d.site = {'CONSOLE_USER': 'root', 'CONSOLE_PASSWORD': 'fixture'}
        d.kernel_started, d.t0 = 1, 0
        sent = []
        d.console_send = lambda text, paced=False: sent.append(text)
        offset = 0

        def prompt(text):
            nonlocal offset
            offset += 100
            d.line_start = offset
            d.challenge_persistent(text)
            d.challenge_persistent(text)  # the same partial line again is not a new prompt
        prompt('Breenix login: ')
        prompt('Breenix login: ')
        prompt('Password: ')
        prompt('bsh /root> ')
        for index in range(1, 4):
            prompt('bsh /root> print(')  # a redraw is not a completed command
            prompt(f'metal-run-{d.run_nonce}-{index} 0')
            prompt('bsh /root> ')
        prompt('Breenix login: ')
        self.assertEqual(sent[:3], ['', 'root', 'fixture'])
        for index, command in enumerate(d.args.run + ['sync'], 1):
            self.assertEqual(sent[index + 2], 'print("\\nmetal-run-' + d.run_nonce + '-' + str(index)
                             + '", run("/bin/bsh", "-c", ' + json.dumps(command) + '))')
        self.assertEqual(sent[-1], 'exit')
        self.assertEqual(d.run_verified, 3)
        self.assertTrue(d.run_done)
        d.run_done, d.run_step, d.sent_at = False, 2, -1
        with self.assertRaises(boot.Finish):
            d.challenge_persistent('Login incorrect')

    def test_run_refreshes_a_login_prompt_with_daemon_output_on_the_same_line(self):
        d = self.driver
        d.args.payload, d.args.mode, d.args.run = 'persistent', 'persistent', ['id']
        d.site = {'CONSOLE_USER': 'root', 'CONSOLE_PASSWORD': 'fixture'}
        d.kernel_started, d.t0 = 1, 0
        sent = []
        d.console_send = lambda text, paced=False: sent.append(text)
        d.line_start = 100
        d.challenge_persistent('Breenix login: bsshd: starting on port 22')
        self.assertEqual(sent, [''])
        d.line_start = 200
        d.challenge_persistent('Breenix login: ')
        self.assertEqual(sent, ['', 'root'])

    def test_run_rejects_a_prompt_without_a_command_status(self):
        d = self.driver
        d.args.payload, d.args.mode, d.args.run = 'persistent', 'persistent', ['false']
        d.kernel_started, d.run_step, d.line_start, d.sent_at = 1, 3, 200, 100
        with self.assertRaises(boot.Finish) as result:
            d.challenge_persistent('bsh /root> ')
        self.assertIn('command 1', result.exception.reason)
        self.assertIn('status', result.exception.reason)
        self.assertFalse(d.run_done)

    def test_run_refuses_a_reported_command_failure(self):
        d = self.driver
        d.args.payload, d.args.mode, d.args.run = 'persistent', 'persistent', ['false']
        d.kernel_started, d.run_step = 1, 3
        with self.assertRaises(boot.Finish) as result:
            d.challenge_persistent('[bsh] command failed status=1')
        self.assertEqual(result.exception.status, m.EXIT_SHORT)
        self.assertFalse(d.run_done)

    def test_run_rejects_nonzero_statuses_and_ignores_echoed_or_wrong_markers(self):
        d = self.driver
        d.args.payload, d.args.mode, d.args.run = 'persistent', 'persistent', ['false']
        d.kernel_started, d.run_step, d.line_start, d.sent_at = 1, 3, 200, 100
        d.challenge_persistent(f'bsh /root> print("metal-run-{d.run_nonce}-1 0")')
        d.challenge_persistent('metal-run-wrong-1 0')
        self.assertEqual(d.run_verified, 0)
        for status in (1, 2, 127, 143):
            d.run_failure = None  # each status represents a separate failed run
            with self.subTest(status=status), self.assertRaises(boot.Finish) as result:
                d.challenge_persistent(f'metal-run-{d.run_nonce}-1 {status}')
            self.assertIn(f'failed with status {status}', result.exception.reason)
            self.assertFalse(d.run_done)

    def test_run_keeps_failure_reason_and_sends_nothing_after_a_failed_status_in_one_batch(self):
        d = self.driver
        d.args.payload, d.args.mode, d.args.run = 'persistent', 'persistent', ['false']
        d.kernel_started, d.run_step, d.t0, d.sent_at = 1, 3, 0, -1
        sent = []
        d.console_send = lambda text, paced=False: sent.append(text)
        d.dir.mkdir(parents=True, exist_ok=True)
        (d.dir / 'serial.txt').touch()
        (d.dir / 'serial.ts').touch()
        (d.dir / 'serial.raw').write_text(f'metal-run-{d.run_nonce}-1 7\nbsh /root> ')
        with self.assertRaises(boot.Finish) as result:
            d.pump_serial()
        self.assertIn('failed with status 7', result.exception.reason)
        self.assertEqual(sent, [])
        self.assertFalse(d.run_done)

    def test_run_deadline_explains_that_commands_never_ran(self):
        d = self.driver
        d.args.payload, d.args.mode, d.args.run = 'persistent', 'persistent', ['id']
        d.kernel_started, d.last_serial = 1, 10000
        with patch.object(m, 'now', return_value=10000), self.assertRaises(boot.Finish) as result:
            d.persistent_deadlines()
        self.assertEqual(result.exception.status, m.EXIT_SHORT)
        self.assertIn('commands never ran', result.exception.reason)

    def test_run_answers_a_prompt_that_a_log_line_completed(self):
        d = self.driver
        d.args.payload, d.args.mode, d.args.run = 'persistent', 'persistent', ['true']
        d.site = {'CONSOLE_USER': 'root', 'CONSOLE_PASSWORD': 'fixture'}
        d.kernel_started, d.t0 = 1, 0
        sent = []
        d.console_send = lambda text, paced=False: sent.append(text)
        d.dir.mkdir(parents=True, exist_ok=True)
        (d.dir / 'serial.txt').touch()
        (d.dir / 'serial.ts').touch()
        # The prompt and the census line after it arrive in one read: the prompt is a complete line.
        raw = d.dir / 'serial.raw'
        raw.write_bytes(b'Breenix login: \r\n[census] cpu0=idle\r\n')
        d.pump_serial()
        self.assertEqual(sent, [''])


if __name__ == '__main__':
    unittest.main()
