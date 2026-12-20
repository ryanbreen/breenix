#!/usr/bin/env python3
"""Host tests for the x86-metal boot loop's tools (scripts/metal): no machine, controller or container needed."""
import hashlib
import importlib.machinery
import importlib.util
import json
from math import ceil
import os
from pathlib import Path
import re
import socket
import shutil
import socketserver
import struct
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import patch, Mock
from types import SimpleNamespace
import urllib.error
import urllib.request
import uuid

TOOLS = Path(__file__).resolve().parents[1] / 'scripts' / 'metal'
FIXTURES = TOOLS / 'fixtures'
WM_MANIFEST = json.loads((TOOLS.parents[1] / 'docs/suites/window-manager.json').read_text())
WM_CASES = sum(len(category['cases']) for category in WM_MANIFEST['categories'])
sys.path.insert(0, str(TOOLS))
import metal_lib as m  # noqa: E402
import metal_image  # noqa: E402


def load_script(name):
    loader = importlib.machinery.SourceFileLoader(name.replace('-', '_'), str(TOOLS / name))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


machine = load_script('metal-machine')
boot = load_script('metal-boot')

def console_hash_helper(root):
    source = root / "scripts/metal/sha512-crypt.rs"
    configured = os.environ.get("CONSOLE_HASH_HELPER")
    if configured:
        return Path(configured)
    helper = root / "target/host-test-tools/sha512-crypt"
    if not helper.is_file() or helper.stat().st_mtime_ns < source.stat().st_mtime_ns:
        helper.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=helper.parent) as work:
            built = Path(work) / helper.name
            subprocess.run(["rustc", "--edition=2021", "-Dwarnings", "-O", source, "-o", built],
                           cwd=root, check=True)
            built.replace(helper)
    return helper



class ToolchainRootTest(unittest.TestCase):
    def test_only_toolchain_suite_admits_fixture_root(self):
        class ReachedStaging(Exception):
            pass

        for mode, suite, disk, refusal in (
            ('default', None, None, 'a toolchain fixture needs a suite boot'),
            ('persistent-install', None, None, 'a toolchain fixture needs a suite boot'),
            ('probe', None, 'install', 'a toolchain fixture needs a suite boot'),
            ('suite', 'toolchain', 'install', 'a toolchain fixture cannot be an install image'),
            ('suite', 'files-io', None, 'a toolchain fixture needs the toolchain suite'),
            ('suite', 'toolchain', None, None),
        ):
            with self.subTest(mode=mode, suite=suite, disk=disk), tempfile.TemporaryDirectory() as temporary:
                directory = Path(temporary)
                args = SimpleNamespace(id='20261121T000000Z-metal', mode=mode, suite=suite, disk=disk,
                                       payload='image', commit='a' * 40, inject=None)
                with patch.object(m, 'STATE', directory / 'state'), \
                     patch.object(m, 'boot_dir', return_value=directory), \
                     patch.object(m, 'stage_dir', return_value=directory / 'stage'), \
                     patch.object(m, 'load_site', return_value={}):
                    driver = boot.Driver(args)
                inputs = driver.stage / 'inputs'
                inputs.mkdir(parents=True)
                (inputs / 'ready').touch()
                seed = inputs / 'ext2.img'
                seed.write_bytes(b'ordinary root')
                fixture = inputs / 'toolchain-root.img'
                fixture.write_bytes(b'toolchain fixture root')
                definition = inputs / 'definition/docs/suites'
                definition.mkdir(parents=True)
                if suite:
                    m.write_json(definition / (suite + '.json'), {'id': suite})
                root_facts = boot.metal_prebuilt.facts(fixture)
                m.write_json(inputs / 'build.json', {
                    'commit': args.commit, 'profile': 'production', 'features': [], 'suite': suite,
                    'toolchain': {'commit': args.commit, 'arch': 'x86_64', 'manifestSha256': 'b' * 64,
                                  'root': root_facts},
                })
                # Run the real input-admission path up to the first root consumer.
                with patch.object(boot.metal_migration, 'in_progress', return_value=False), \
                     patch.object(driver, 'prepare_install', side_effect=ReachedStaging), \
                     patch.object(boot.metal_persist, 'layout', return_value=None), \
                     patch.object(boot.metal_root, 'stage_root', side_effect=ReachedStaging):
                    if refusal:
                        with self.assertRaisesRegex(boot.Finish, refusal) as rejected:
                            driver.prepare_payload()
                        self.assertEqual(rejected.exception.status, m.EXIT_CANCELLED)
                        self.assertEqual(seed.read_bytes(), b'ordinary root')
                        self.assertEqual(fixture.read_bytes(), b'toolchain fixture root')
                    else:
                        with self.assertRaises(ReachedStaging):
                            driver.prepare_payload()
                        self.assertEqual(seed.read_bytes(), b'toolchain fixture root')
                        self.assertEqual(driver.delivery['build']['ext2'], root_facts)


class StateTest(unittest.TestCase):
    """Points the library's state and run folders at a private temporary directory."""

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        root = Path(self.temporary.name)
        self.saved = (m.STATE, m.RUN, m.SITE_PATH)
        m.STATE, m.RUN = root / 'state', root / 'run'
        m.STATE.mkdir()
        m.RUN.mkdir()

    def tearDown(self):
        m.STATE, m.RUN, m.SITE_PATH = self.saved
        self.temporary.cleanup()

    def ready(self):
        m.write_json(m.RUN / 'ready.json', {'pid': os.getpid(), 'ready': m.now()})


class ScreenPictureUploadTest(StateTest):
    def test_proof_gpu_ordered_parts_and_shared_cap(self):
        import gt710_upload as upload
        import io
        class Handler:
            def __init__(self, path, body):
                self.path, self.rfile, self.connection = path, io.BytesIO(body), self
                self.headers = {'Content-Length': str(len(body)), 'X-Content-SHA256': hashlib.sha256(body).hexdigest()}
                self.code = None
            def settimeout(self, value): pass
            def shutdown(self, direction): pass
            def send_error(self, code, *args): self.code = code
            def send_response(self, code): self.code = code
            def send_header(self, *args): pass
            def end_headers(self): pass
        directory = m.STATE / 'boots/sample'; directory.mkdir(parents=True)
        route = '/gt710-upload/' + 'a' * 64
        intent = dict(id='sample', route=route, suite='gpu', complete=True, bytes=123)
        m.write_json(m.STATE / 'gt710-upload.json', intent)
        m.write_json(directory / 'run.json', dict(screenProof=False))
        def send(index, body):
            handler = Handler(route + f'/screens/pictures/{index}', body)
            upload.receive(handler)
            return handler.code
        with patch.object(m, 'read_lease', return_value=dict(id='sample', state='powered')):
            self.assertEqual(send(0, b'production'), 404)
            ordinary = Handler(route + '/pictures/0', b'gpu-production')
            upload.receive(ordinary); self.assertEqual(ordinary.code, 404)
            m.write_json(directory / 'run.json', dict(screenProof=True))
            ordinary = Handler(route + '/pictures/0', b'gpu-proof')
            upload.receive(ordinary); self.assertEqual(ordinary.code, 200)
            # A full SCR1 record is reconstructed under one wire digest from ordered requests.
            body = b'SCR1' + b'x' * (2 * 1024 * 1024 + 37)
            self.assertEqual(send(1, b'reordered'), 404)
            for index, part in enumerate((body[:2<<20], body[2<<20:])):
                self.assertEqual(send(index, part), 200)
            whole = b''.join((directory / f'screen-part-{i:04}.bin').read_bytes() for i in range(2))
            self.assertEqual(hashlib.sha256(whole).digest(), hashlib.sha256(body).digest())
            self.assertEqual(send(0, b'duplicate'), 404)
            current = m.read_json(m.STATE / 'gt710-upload.json')
            current['bytes'] = upload.MAX_TOTAL - len(body) - 1
            m.write_json(m.STATE / 'gt710-upload.json', current)
            self.assertEqual(send(2, b'over-cap'), 400)
            self.assertFalse((directory / 'screen-part-0002.bin').exists())
            self.assertFalse((directory / 'screen-part-0002.bin.partial').exists())
            self.assertIn('declared byte bound', m.read_json(directory / 'native-upload-refused.json')['reason'])
            self.assertEqual((directory / 'screen-part-0000.bin').read_bytes(), body[:2<<20])
            # A sequence shares the root budget with earlier suites, rather than resetting it.
            m.write_json(m.STATE / 'gt710-upload.json', dict(id='sample', route=route,
                suite='console,gpu', aggregateBytes=upload.MAX_TOTAL-1,
                suiteSlots=dict(gpu=dict(id='sample', route=route+'/suites/gpu', suite='gpu', complete=True))))
            handler = Handler(route+'/suites/gpu/screens/pictures/0', b'over-cap')
            upload.receive(handler); self.assertEqual(handler.code, 400)
            scoped = directory/'native-suites/gpu'
            self.assertIn('declared byte bound', m.read_json(scoped/'native-upload-refused.json')['reason'])
            self.assertFalse((scoped/'screen-part-0000.bin').exists())



class CrcUploadTest(StateTest):
    def test_proof_crc_admission_and_caps(self):
        import gt710_upload as upload
        import io
        class Handler:
            def __init__(self, path):
                self.path, self.rfile, self.connection = path, io.BytesIO(b'x'), self
                self.headers = {'Content-Length': '1', 'X-Content-SHA256': hashlib.sha256(b'x').hexdigest()}
                self.code = None
            def settimeout(self, value): pass
            def shutdown(self, direction): pass
            def send_error(self, code, *args): self.code = code
            def send_response(self, code): self.code = code
            def send_header(self, *args): pass
            def end_headers(self): pass
        directory = m.STATE / 'boots/sample'; directory.mkdir(parents=True)
        route = '/gt710-upload/' + 'a'*64
        with patch.object(m, 'read_lease', return_value=dict(id='sample', state='powered')):
            for suite in ('gpu', 'breengel'):
                for proof in (False, True):
                    m.write_json(directory/'run.json', dict(screenProof=proof))
                    m.write_json(m.STATE/'gt710-upload.json', dict(id='sample', route=route, suite=suite, complete=True))
                    h = Handler(route+'/diagnostics/crc-'+suite+'-'+'1'*16)
                    upload.receive(h); self.assertEqual(h.code, 200 if proof else 404)
                h = Handler(route+'/diagnostics/other')
                upload.receive(h); self.assertEqual(h.code, 404)
                count = upload.crc_checkpoint_cap(suite)
                state = dict(id='sample', route=route, suite=suite, complete=True,
                             diagnosticUploads={str(i): {} for i in range(count)})
                m.write_json(m.STATE/'gt710-upload.json', state)
                h = Handler(route+'/diagnostics/crc-'+suite+'-'+'2'*16)
                upload.receive(h); self.assertEqual(h.code, 404)


class SerialCleanerTest(unittest.TestCase):
    def clean(self, *chunks):
        cleaner = m.SerialCleaner()
        return ''.join(cleaner.feed(chunk) for chunk in chunks)

    def test_line_endings(self):
        self.assertEqual(self.clean(b'one\r\ntwo\rthree\n'), 'one\ntwo\nthree\n')

    def test_escape_sequences_and_nuls_are_removed(self):
        self.assertEqual(self.clean(b'\x1b[1;37;40mBIOS\x1b[0m\x00 ok\n'), 'BIOS ok\n')
        self.assertEqual(self.clean(b'\x1b]0;title\x07\x1b(Bplain\n'), 'plain\n')

    def test_cursor_positioning_breaks_lines(self):
        self.assertEqual(self.clean(b'F2 = Setup\x1b[5;1HF11 = Boot Manager\x1b[2J\n'),
                         'F2 = Setup\nF11 = Boot Manager\n')

    def test_sequences_and_characters_split_across_reads(self):
        self.assertEqual(self.clean(b'a\x1b[3', b'1mb\xe2\x80', b'\x94c\n'), 'ab—c\n')

    def test_backspace_edits_the_line(self):
        cleaner = m.SerialCleaner()
        cleaner.feed(b'abc\b')
        self.assertEqual(cleaner.line, 'ab')


class RedactorTest(unittest.TestCase):
    def setUp(self):
        self.site = m.load_site(FIXTURES / 'redact-site.env')
        self.redact = m.Redactor(self.site)

    def test_fixture_matches_expected(self):
        text = (FIXTURES / 'redact-input.txt').read_text()
        self.assertEqual(self.redact(text), (FIXTURES / 'redact-expected.txt').read_text())

    def test_nothing_private_survives(self):
        out = self.redact((FIXTURES / 'redact-input.txt').read_text())
        for key, value in self.site.items():
            if key != 'REDACT_IDENTIFIERS':
                if len(value) >= 4 or m.SECRET_KEYS.search(key) or value in m.identifier_list(self.site):
                    self.assertEqual(self.redact(value), '<site>')
                else:
                    self.assertEqual(self.redact(value), value)
        for name in m.identifier_list(self.site):
            self.assertNotIn(name, out)
        self.assertIsNone(re.search(r'\b\d{1,3}(\.\d{1,3}){3}\b', out))
        self.assertIsNone(re.search(r'([0-9A-Fa-f]{2}[:-]){5}[0-9A-Fa-f]{2}', out))
        self.assertNotIn('fe80', out)
        self.assertNotIn('/Users/', out)
        self.assertNotIn('/var/lib/breenix-metal', out)

    def test_ordinary_text_is_kept(self):
        for text in ('at 12:34:56', 'version 1.2.3', 'ratio 3:2', 'code 0x7f', '[timer] 1000 Hz',
                     'Breenix boot.img over DHCP on port 8240', 'HTTP device NIC.Embedded.2-1-1'):
            self.assertEqual(m.Redactor({})(text), text)

    def test_digits_and_commit_ids_survive(self):
        for text in ('0123456789', '0 1 2 3 4 5 6 7 8 9', 'commit 14a0ff0c', 'sha256 ' + '3a7b' * 16,
                     '{"t": 1792203213.123, "seconds": 3.2}', 'ratio 3:2', 'v1.2.3'):
            self.assertEqual(self.redact(text), text)

    def test_private_values_are_whole_tokens(self):
        for value in (self.site['IDRAC_PASSWORD'], 'fixturehost', 'FX12345', 'fixtureauto'):
            self.assertEqual(self.redact('value="' + value + '"'), 'value="<site>"')
            self.assertEqual(self.redact('prefix' + value + 'suffix'), 'prefix' + value + 'suffix')
            self.assertEqual(self.redact('value=' + value + '.'), 'value=<site>.')
            self.assertEqual(self.redact('value:' + value), 'value:<site>')

    def test_short_explicit_identifiers_and_credentials_still_mask(self):
        redact = m.Redactor({'IDRAC_USER': 'u', 'IDRAC_PASSWORD': 'p', 'REDACT_IDENTIFIERS': 'x'})
        self.assertEqual(redact('user=u password=p host=x'), 'user=<site> password=<site> host=<site>')

    def test_digits_and_commit_ids_survive_site_configuration(self):
        text = ('3 13 33 1234 82403 12:34:56 1.2.3 ratio 3:2 seconds=3 '
                'commit=3abc8240def12345 0193b1d86dd372ec891bae799f6da20deef16fc1')
        self.assertEqual(self.redact(text), text)
        event = {'event': 'power-on', 'seconds': 3, 'commit': '3abc8240def12345'}
        self.assertEqual(json.loads(self.redact(json.dumps(event))), event)

    def test_operator_uid_names_nothing_but_the_operator_still_masks(self):
        redact = m.Redactor({'OPERATOR_UID': '1000', 'OPERATOR_USER': 'fixtureop', 'OPERATOR_PASSWORD': 'Fx9kQ2mPz7Lr4Wt8'})
        self.assertEqual(redact('uid=1000(fixtureop) restarts in 1000 ms password Fx9kQ2mPz7Lr4Wt8'),
                         'uid=1000(<site>) restarts in 1000 ms password <site>')

    def test_identifiers_match_whole_tokens(self):
        for name in ('fixturehost', 'fixture-container', 'FX12345', 'fixtureauto',
                     self.site['IDRAC_PASSWORD']):
            self.assertEqual(self.redact('name="' + name + '"'), 'name="<site>"')
            self.assertEqual(self.redact('prefix' + name + 'suffix'), 'prefix' + name + 'suffix')
        self.assertEqual(self.redact('http://fixturehost:8240/'), 'http://<site>:<site>/')

    def test_url_path_components_are_private(self):
        redact = m.Redactor({'BOOT_URL': 'http://fixture.invalid/private-folder/payload.efi'})
        for text in ('http://fixture.invalid/private-folder/payload.efi', 'fixture.invalid',
                     '/private-folder/payload.efi', 'private-folder', 'payload.efi'):
            self.assertEqual(redact(text), '<site>')

    def test_list_never_carries_a_credential(self):
        names = m.identifier_list(self.site)
        self.assertIn('fixtureauto', names)
        self.assertIn('FX12345', names)
        self.assertNotIn(self.site['IDRAC_PASSWORD'], names)
        listed = subprocess.run([sys.executable, str(TOOLS / 'redact'), '--site', str(FIXTURES / 'redact-site.env'),
                                 '--list'], capture_output=True, text=True, check=True).stdout
        self.assertNotIn(self.site['IDRAC_PASSWORD'], listed)
        self.assertIn('fixturehost', listed.split())

    def test_cli_redacts_stdin(self):
        out = subprocess.run([sys.executable, str(TOOLS / 'redact'), '--site', str(FIXTURES / 'redact-site.env')],
                             input='from 192.0.2.66 as fixtureauto\n', capture_output=True, text=True, check=True)
        self.assertEqual(out.stdout, 'from <site> as <site>\n')


class HttpServerTest(StateTest):
    def setUp(self):
        super().setUp()
        with socket.socket() as probe:
            probe.bind(('127.0.0.1', 0))
            self.port = probe.getsockname()[1]
        site = Path(self.temporary.name) / 'site.env'
        site.write_text(f'BOOT_URL=http://127.0.0.1:{self.port}/breenix/boot.img\nHTTP_LISTEN_PORT={self.port}\n')
        environment = dict(os.environ, BREENIX_METAL_SITE=str(site), BREENIX_METAL_STATE=str(m.STATE))
        self.server = subprocess.Popen([sys.executable, str(TOOLS / 'metal-http')], env=environment)
        deadline = time.time() + 10
        while time.time() < deadline:
            with socket.socket() as client:
                if client.connect_ex(('127.0.0.1', self.port)) == 0:
                    break
            time.sleep(0.05)
        self.url = f'http://127.0.0.1:{self.port}/breenix/boot.img'
        self.image = Path(self.temporary.name) / 'boot.img'
        self.image.write_bytes(os.urandom(3 << 20))
        self.digest = hashlib.sha256(self.image.read_bytes()).hexdigest()

    def tearDown(self):
        self.server.terminate()
        self.server.wait()
        super().tearDown()

    def request(self, method='GET', url=None):
        try:
            with urllib.request.urlopen(urllib.request.Request(url or self.url, method=method), timeout=10) as reply:
                return reply.status, dict(reply.headers), reply.read()
        except urllib.error.HTTPError as error:
            with error:
                return error.code, dict(error.headers), b''

    def log(self):
        return [json.loads(line) for line in (m.STATE / 'http.jsonl').read_text().splitlines()]

    def wait_complete(self):
        """The client holds the body before the server has recorded the transfer; wait for its log entry."""
        deadline = time.time() + 10
        while time.time() < deadline and not any(e['event'] == 'complete' for e in self.log()):
            time.sleep(0.02)

    def test_probe_file_does_not_consume_firmware_transfer(self):
        from metal_probe import PROBE_PATH, PROBE_SHA256
        m.stage('20261017T000000Z-metal', self.image, self.digest, self.image.stat().st_size, 'application/efi')
        url = f'http://127.0.0.1:{self.port}' + PROBE_PATH
        for _ in range(2):
            status, _, body = self.request(url=url)
            self.assertEqual(status, 200)
            self.assertEqual(len(body), 128 * 1024)
            self.assertEqual(hashlib.sha256(body).hexdigest(), PROBE_SHA256)
        self.assertFalse(m.read_json(m.STATE / 'stage/current.json').get('served'))
        self.assertEqual(self.request()[0], 200)
        self.wait_complete()
        self.assertEqual(self.request()[0], 404)

    def test_nothing_staged_is_404(self):
        self.assertEqual(self.request()[0], 404)
        self.assertEqual(self.request('HEAD')[0], 404)

    def test_native_upload_readiness_preserves_the_validated_startup_slot(self):
        import gt710_upload
        boot_id = '20261104T000000Z-metal'
        directory = m.boot_dir(boot_id)
        directory.mkdir(parents=True)
        site = dict(BOOT_URL=self.url, HTTP_LISTEN_PORT=str(self.port))
        target = gt710_upload.prepare(directory, boot_id, site, suite='console')
        m.write_json(m.STATE / m.LEASE, dict(id=boot_id, state='claimed'))
        args = SimpleNamespace(id=boot_id, mode='suite', payload='image', suite='console',
                               case='screen', inject=None, serve_as=None)
        with patch.object(m, 'load_site', return_value=site):
            driver = boot.Driver(args)
        driver.do_stage()
        self.assertEqual(self.request('HEAD', target)[0], 204)
        self.assertNotIn('complete', m.read_json(m.STATE / 'gt710-upload.json'))
        self.assertFalse((directory / 'native-upload.json').exists())
        m.write_json(m.STATE / m.LEASE, dict(id=boot_id, state='powered'))
        body = b'native startup evidence\n'
        for digest, status in [('0' * 64, 400), (hashlib.sha256(body).hexdigest(), 200)]:
            request = urllib.request.Request(target, data=body, method='PUT', headers={
                'Content-Length': str(len(body)), 'X-Content-SHA256': digest})
            try:
                with urllib.request.urlopen(request, timeout=10) as reply:
                    self.assertEqual(reply.status, status)
            except urllib.error.HTTPError as error:
                with error:
                    self.assertEqual(error.code, status)
        deadline = time.time() + 10
        while not (directory / 'native-upload.json').exists() and time.time() < deadline:
            time.sleep(0.02)
        self.assertEqual((directory / 'gt710-pixels.rle').read_bytes(), body)
        self.assertTrue(m.read_json(directory / 'native-upload.json')['complete'])

    def test_one_complete_transfer_then_404(self):
        m.stage('20261017T000000Z-metal', self.image, self.digest, self.image.stat().st_size, 'application/vnd.efi-img')
        status, headers, _ = self.request('HEAD')
        self.assertEqual(status, 200)
        self.assertEqual(headers['Content-Type'], 'application/vnd.efi-img')
        self.assertEqual(int(headers['Content-Length']), 3 << 20)
        status, _, body = self.request()
        self.assertEqual((status, hashlib.sha256(body).hexdigest()), (200, self.digest))
        self.wait_complete()
        self.assertEqual(self.request()[0], 404)
        self.assertEqual(self.request('HEAD')[0], 404)
        complete = [entry for entry in self.log() if entry['event'] == 'complete']
        self.assertEqual(len(complete), 1)
        self.assertTrue(complete[0]['matches'])
        self.assertTrue(all('client' not in entry and 'address' not in entry for entry in self.log()))

    def test_a_broken_transfer_can_be_retried(self):
        m.stage('20261017T000000Z-metal', self.image, self.digest, self.image.stat().st_size, 'application/efi')
        with socket.create_connection(('127.0.0.1', self.port)) as client:
            client.sendall(b'GET /breenix/boot.img HTTP/1.1\r\nHost: x\r\n\r\n')
            client.recv(65536)
        deadline = time.time() + 10
        while time.time() < deadline and not any(e['event'] == 'broken' for e in self.log()):
            time.sleep(0.05)
        self.assertTrue(any(e['event'] == 'broken' for e in self.log()))
        status, _, body = self.request()
        self.assertEqual((status, hashlib.sha256(body).hexdigest()), (200, self.digest))
        self.wait_complete()
        self.assertEqual(self.request()[0], 404)

    def test_byte_ranges_count_once_the_whole_file_is_covered(self):
        m.stage('20261017T000000Z-metal', self.image, self.digest, self.image.stat().st_size, 'application/efi')
        size = self.image.stat().st_size
        data = self.image.read_bytes()
        parts = []
        for header in (f'bytes=0-{(1 << 20) - 1}', f'bytes={1 << 20}-'):
            request = urllib.request.Request(self.url, headers={'Range': header})
            with urllib.request.urlopen(request, timeout=10) as reply:
                self.assertEqual(reply.status, 206)
                parts.append(reply.read())
                self.assertIn('Content-Range', reply.headers)
        self.assertEqual(b''.join(parts), data)
        self.wait_complete()
        self.assertEqual(self.request()[0], 404)
        complete = [entry for entry in self.log() if entry['event'] == 'complete']
        self.assertEqual(len(complete), 1)
        self.assertTrue(complete[0]['matches'] and complete[0]['ranged'])
        self.assertEqual(size, 3 << 20)

    def test_an_unsatisfiable_range_is_416(self):
        m.stage('20261017T000000Z-metal', self.image, self.digest, self.image.stat().st_size, 'application/efi')
        request = urllib.request.Request(self.url, headers={'Range': f'bytes={4 << 20}-'})
        with self.assertRaises(urllib.error.HTTPError) as caught:
            urllib.request.urlopen(request, timeout=10)
        with caught.exception:
            self.assertEqual(caught.exception.code, 416)
        self.assertEqual(self.request()[0], 200)

    def test_other_paths_are_404(self):
        m.stage('20261017T000000Z-metal', self.image, self.digest, self.image.stat().st_size, 'application/efi')
        self.assertEqual(self.request(url=f'http://127.0.0.1:{self.port}/other')[0], 404)
        self.assertEqual(self.request()[0], 200)


class LeaseAndRecordTest(StateTest):
    def test_no_lease_before_reconciliation(self):
        with self.assertRaises(m.NotReady):
            m.claim_lease({'id': 'a', 'pid': os.getpid()}, wait=False)

    def test_one_holder_at_a_time(self):
        self.ready()
        m.claim_lease({'id': 'a', 'pid': os.getpid()}, wait=False)
        with self.assertRaises(m.Busy):
            m.claim_lease({'id': 'b', 'pid': os.getpid()}, wait=False)
        self.assertFalse(m.update_lease('b'))
        self.assertTrue(m.update_lease('a', phase='post'))
        self.assertFalse(m.release_lease('b'))
        self.assertTrue(m.release_lease('a'))
        m.claim_lease({'id': 'b', 'pid': os.getpid()}, wait=False)

    def test_quarantine_refuses_and_is_not_released_by_its_holder(self):
        self.ready()
        m.claim_lease({'id': 'a', 'pid': os.getpid()}, wait=False)
        m.quarantine_lease('a', 'power-off failed')
        with self.assertRaises(m.Quarantined):
            m.claim_lease({'id': 'b', 'pid': os.getpid()}, wait=True)
        self.assertFalse(m.release_lease('a'))
        m.update_lease('a', state='powered')
        self.assertEqual(m.read_lease()['state'], 'quarantined')

    def test_records_close_once_with_increasing_sequence(self):
        first, second = m.boot_dir('one'), m.boot_dir('two')
        first.mkdir(parents=True)
        second.mkdir(parents=True)
        self.assertTrue(m.close_record(first, 124, 'driver'))
        self.assertFalse(m.close_record(first, 0, 'reaper'))
        self.assertTrue(m.close_record(second, 137, 'reaper'))
        self.assertEqual((first / 'exit-status').read_text(), '124\n')
        self.assertEqual((second / 'ended-by').read_text(), 'reaper\n')
        entries = [json.loads(line) for line in (m.STATE / 'finished.jsonl').read_text().splitlines()]
        self.assertEqual(entries, [{'id': 'one', 'seq': 1}, {'id': 'two', 'seq': 2}])

    def test_post_budget(self):
        self.assertEqual(m.post_budget(), 600)
        for seconds in (106, 95, 120):
            m.record_post_time('x', seconds)
        self.assertEqual(m.post_budget(), 240)


class FakeController:
    """Answers the machine service's queue protocol for a machine with a power state."""

    def __init__(self, path, power='On'):
        self.power, self.forceoff_works, self.requests = power, True, []
        controller = self

        class Handler(socketserver.StreamRequestHandler):
            def handle(self):
                request = json.loads(self.rfile.readline())
                controller.requests.append(request)
                self.wfile.write(json.dumps(controller.answer(request)).encode() + b'\n')

        class Server(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
            daemon_threads = True
        self.server = Server(str(path), Handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def answer(self, request):
        if request['op'] == 'ipmi':
            if request['args'][:3] == ['chassis', 'power', 'off']:
                self.power = 'Off'
            return {'ok': True, 'output': ''}
        path, method = request['path'], request['method']
        if method == 'POST' and path.endswith('ComputerSystem.Reset'):
            if request['body']['ResetType'] == 'ForceOff' and self.forceoff_works:
                self.power = 'Off'
            return {'ok': True, 'status': 204, 'body': None}
        if method == 'GET' and 'PowerState' in path:
            return {'ok': True, 'status': 200, 'body': {'PowerState': self.power}}
        if method == 'GET' and 'Boot' in path:
            return {'ok': True, 'status': 200, 'body': {'Boot': {'BootSourceOverrideEnabled': 'Disabled'}}}
        return {'ok': True, 'status': 200, 'body': {}}

    def close(self):
        self.server.shutdown()
        self.server.server_close()

    def resets(self, kind):
        return sum(1 for r in self.requests if r.get('body') and r['body'].get('ResetType') == kind)


class ReaperTest(StateTest):
    def setUp(self):
        super().setUp()
        self.controller = FakeController(m.RUN / 'bmc.sock')
        self.machine = machine.Machine({})
        self.saved_settle = machine.QUARANTINE_SETTLE_SECONDS
        machine.QUARANTINE_SETTLE_SECONDS = 0
        self.ready()

    def tearDown(self):
        machine.QUARANTINE_SETTLE_SECONDS = self.saved_settle
        self.controller.close()
        super().tearDown()

    def dead_pid(self):
        child = subprocess.Popen([sys.executable, '-c', 'pass'])
        child.wait()
        return child.pid

    def open_boot(self, boot_id, **lease):
        directory = m.boot_dir(boot_id)
        directory.mkdir(parents=True)
        m.write_json(m.STATE / m.LEASE, dict({'id': boot_id, 'heartbeat': m.now(), 'state': 'powered'}, **lease))
        return directory

    def test_a_dead_driver_is_powered_off_and_closed_137(self):
        directory = self.open_boot('20261017T000001Z-metal', pid=self.dead_pid())
        self.machine.reap()
        self.assertEqual(self.controller.power, 'Off')
        self.assertEqual((directory / 'exit-status').read_text(), '137\n')
        self.assertEqual((directory / 'ended-by').read_text(), 'reaper\n')
        self.assertIsNone(m.read_lease())

    def test_a_stale_heartbeat_is_ended_137(self):
        directory = self.open_boot('20261017T000002Z-metal', pid=os.getpid(), heartbeat=m.now() - 31)
        self.machine.reap()
        self.assertEqual((directory / 'exit-status').read_text(), '137\n')

    def test_the_attempt_ceiling_is_enforced_124(self):
        directory = self.open_boot('20261017T000003Z-metal', pid=os.getpid(), ceilingAt=m.now() - 1)
        self.machine.reap()
        self.assertEqual(self.controller.power, 'Off')
        self.assertEqual((directory / 'exit-status').read_text(), '124\n')

    def test_a_live_boot_is_left_alone(self):
        self.open_boot('20261017T000004Z-metal', pid=os.getpid(), ceilingAt=m.now() + 600)
        self.machine.reap()
        self.assertEqual(self.controller.power, 'On')
        self.assertIsNotNone(m.read_lease())

    def test_a_stray_power_on_is_powered_off_after_its_grace(self):
        # An operator's power-on becomes a persistent session at the boot manager's question; until the grace has
        # passed, a power-on without a lease is left alone.
        self.machine.reap()
        self.assertEqual(self.controller.power, 'On')
        self.machine.last_power_check = 0
        self.machine.stray_since -= machine.STRAY_GRACE_SECONDS
        self.machine.reap()
        self.assertEqual(self.controller.power, 'Off')
        events = [json.loads(line)['event'] for line in (m.STATE / 'machine-events.jsonl').read_text().splitlines()]
        self.assertIn('stray-power-on', events)

    def test_a_stray_power_on_during_build_is_powered_off_without_releasing_the_lease(self):
        directory = self.open_boot('20261017T000008Z-metal', pid=os.getpid(), state='claimed')
        self.machine.reap()
        self.assertEqual(self.controller.power, 'Off')
        self.assertEqual(m.read_lease()['id'], directory.name)
        self.assertFalse((directory / 'ended').exists())

    def test_failed_stray_power_off_quarantines_without_relocking(self):
        directory = self.open_boot('20261017T000010Z-metal', pid=os.getpid(), state='claimed')
        with patch.object(m, 'force_off_and_wait', return_value=False):
            self.machine.reap()
        self.assertEqual(m.read_lease()['state'], 'quarantined')
        self.assertEqual(m.read_lease()['id'], directory.name)

    def test_a_failed_power_off_quarantines_until_a_retry_succeeds(self):
        self.controller.forceoff_works = False
        saved = m.POWER_OFF_SECONDS
        m.POWER_OFF_SECONDS = 1
        try:
            directory = self.open_boot('20261017T000005Z-metal', pid=self.dead_pid())
            self.machine.end_boot(m.read_lease(), 137, 'test')
        finally:
            m.POWER_OFF_SECONDS = saved
        self.assertEqual(m.read_lease()['state'], 'quarantined')
        self.assertEqual((directory / 'exit-status').read_text(), '137\n')
        with self.assertRaises(m.Quarantined):
            m.claim_lease({'id': 'next', 'pid': os.getpid()}, wait=False)
        for retry in range(1, 4):
            lease = m.read_lease()
            lease['lastRetry'] = 0
            m.write_json(m.STATE / m.LEASE, lease)
            self.machine.reap()
            self.assertEqual(m.read_lease()['retries'], retry)
        self.assertFalse(any(r['op'] == 'ipmi' and r['args'][:2] == ['chassis', 'power'] for r in self.controller.requests))
        lease = m.read_lease()
        lease['lastRetry'] = 0
        m.write_json(m.STATE / m.LEASE, lease)
        self.machine.reap()
        self.assertTrue(any(r['op'] == 'ipmi' and r['args'][:3] == ['chassis', 'power', 'off']
                            for r in self.controller.requests))
        self.assertIsNone(m.read_lease())

    def test_a_quarantine_lifts_on_the_first_retry_that_reads_off(self):
        self.open_boot('20261017T000006Z-metal', pid=os.getpid())
        m.quarantine_lease('20261017T000006Z-metal', 'injected')
        lease = m.read_lease()
        lease['lastRetry'] = 0
        m.write_json(m.STATE / m.LEASE, lease)
        self.machine.reap()
        self.assertEqual(self.controller.power, 'Off')
        self.assertIsNone(m.read_lease())

    def test_reconciliation_quarantines_failed_power_off_without_relocking(self):
        with patch.object(m, 'force_off_and_wait', return_value=False):
            machine.reconcile()
        self.assertEqual(m.read_lease()['state'], 'quarantined')
        self.assertTrue(m.machine_ready())
        with self.assertRaises(m.Quarantined):
            m.claim_lease({'id': 'next', 'pid': os.getpid()}, wait=False)

    def test_reaper_and_reconciliation_restore_inventory_after_interrupted_setup(self):
        self.open_boot('20261017T000012Z-metal', pid=self.dead_pid(), mode='setup')
        self.machine.reap()
        resets = [r for r in self.controller.requests if r.get('path') == m.LC_ATTRIBUTES]
        self.assertTrue(any(r.get('body') == {'Attributes': m.EXPECTED_LC} for r in resets))
        self.controller.requests.clear()
        machine.reconcile()
        resets = [r for r in self.controller.requests if r.get('path') == m.LC_ATTRIBUTES]
        self.assertTrue(any(r.get('body') == {'Attributes': m.EXPECTED_LC} for r in resets))

    def test_reconciliation_closes_open_records_and_powers_off_first(self):
        directory = m.boot_dir('20261017T000007Z-metal')
        directory.mkdir(parents=True)
        (m.RUN / 'ready.json').unlink()
        m.stage('20261017T000007Z-metal', '/nonexistent', 'x', 1, 'application/efi')
        machine.reconcile()
        self.assertEqual(self.controller.power, 'Off')
        self.assertEqual((directory / 'exit-status').read_text(), '137\n')
        self.assertEqual((directory / 'ended-by').read_text(), 'reconciliation\n')
        self.assertFalse((m.STATE / 'stage' / 'current.json').exists())
        self.assertTrue(m.machine_ready())
        events = [json.loads(line)['event'] for line in (m.STATE / 'machine-events.jsonl').read_text().splitlines()]
        self.assertLess(events.index('reconciliation-power-off'), events.index('reconciliation-done'))


class QueueTest(unittest.TestCase):
    def test_requests_are_spaced_and_power_off_goes_first(self):
        order = []
        entered = threading.Event()
        release = threading.Event()

        class Controller:
            def redfish(self, method, path, body):
                order.append((path, time.monotonic()))
                if path == '/read0':
                    entered.set()
                    if not release.wait(10):
                        raise RuntimeError('test request was not released')
                time.sleep(0.05)
                return {'ok': True}
        saved = machine.SPACING_SECONDS
        machine.SPACING_SECONDS = 0.2
        try:
            queue = machine.Queue(Controller())
            threads = [threading.Thread(target=queue.submit, args=({'op': 'redfish', 'method': 'GET',
                                                                     'path': f'/read{i}', 'priority': 1},))
                       for i in range(3)]
            threads[0].start()
            self.assertTrue(entered.wait(10))
            for thread in threads[1:]:
                thread.start()
            off = threading.Thread(target=queue.submit, args=({'op': 'redfish', 'method': 'POST', 'path': '/off',
                                                                'priority': 0},))
            off.start()
            with queue.condition:
                self.assertTrue(queue.condition.wait_for(lambda: len(queue.heap) == 3, timeout=10))
            release.set()
            for thread in threads + [off]:
                thread.join()
        finally:
            release.set()
            machine.SPACING_SECONDS = saved
        self.assertEqual(len(order), 4)
        self.assertEqual(order[1][0], '/off')
        gaps = [later[1] - earlier[1] for earlier, later in zip(order, order[1:])]
        self.assertTrue(all(gap >= 0.2 for gap in gaps), gaps)

    def test_power_off_overtakes_read_during_pacing(self):
        order = []
        controller = Mock()
        controller.redfish.side_effect = lambda method, path, body: (order.append(path) or {'ok': True})
        queue = machine.Queue(controller)
        queue.last_end = time.monotonic() + 1
        read = threading.Thread(target=queue.submit, args=({'op': 'redfish', 'method': 'GET',
                                                          'path': '/read', 'priority': 1},))
        read.start()
        # The worker must leave the read in the queue until dispatch, even while pacing.
        with queue.condition:
            self.assertTrue(queue.condition.wait_for(lambda: len(queue.heap) == 1, timeout=10))
        off = threading.Thread(target=queue.submit, args=({'op': 'redfish', 'method': 'POST',
                                                         'path': '/off', 'priority': 0},))
        off.start()
        read.join(15)
        off.join(15)
        self.assertEqual(order, ['/off', '/read'])


class PayloadTest(unittest.TestCase):
    def test_hang_efi_is_a_pe32plus_efi_application(self):
        image = metal_image.hang_efi()
        self.assertEqual(image[:2], b'MZ')
        pe = struct.unpack_from('<I', image, 0x3c)[0]
        self.assertEqual(image[pe:pe + 4], b'PE\0\0')
        machine_type, sections, _, _, _, optional_size, characteristics = struct.unpack_from('<HHIIIHH', image, pe + 4)
        self.assertEqual((machine_type, sections, optional_size), (0x8664, 2, 240))
        self.assertFalse(characteristics & 0x0001, 'relocations must not be marked stripped')
        optional = pe + 24
        self.assertEqual(struct.unpack_from('<H', image, optional)[0], 0x20b)
        entry = struct.unpack_from('<I', image, optional + 16)[0]
        subsystem = struct.unpack_from('<H', image, optional + 68)[0]
        self.assertEqual(subsystem, 10)
        reloc_rva, reloc_size = struct.unpack_from('<II', image, optional + 112 + 5 * 8)
        self.assertEqual((reloc_rva, reloc_size), (0x2000, 12))
        name, virtual_size, rva, raw_size, raw_pointer = struct.unpack_from('<8sIIII', image, optional + 240)
        self.assertEqual((name.rstrip(b'\0'), rva, entry), (b'.text', 0x1000, 0x1000))
        code = image[raw_pointer:raw_pointer + virtual_size]
        self.assertEqual(code[:3], b'\x48\x8d\x35')
        target = 7 + struct.unpack_from('<i', code, 3)[0]
        self.assertTrue(code[target:].startswith(metal_image.HANG_LINE + b'\0'))
        self.assertIn(b'\xfa\xf4\xeb\xfc', code, 'cli; hlt; jmp back to cli')
        self.assertEqual(len(image) % 0x200, 0)

    def stub(self, directory, code=b'\x90\xc3' + metal_image.STUB_MAGIC + b'\0' * 16):
        path = Path(directory) / 'stub.efi'
        path.write_bytes(metal_image.pe32plus(code))
        return path

    def test_stub_efi_appends_the_disk_as_a_section_and_fills_in_the_record(self):
        with tempfile.TemporaryDirectory() as directory:
            stub = self.stub(directory)
            disk = Path(directory) / 'disk.img'
            content = bytes(range(256)) * 41 + b'end'
            disk.write_bytes(content)
            facts = metal_image.stub_efi(stub, disk, Path(directory) / 'boot.efi')
            image = (Path(directory) / 'boot.efi').read_bytes()
        self.assertEqual((facts['size'], facts['disk']['size']), (len(image), len(content)))
        self.assertEqual(facts['sha256'], hashlib.sha256(image).hexdigest())
        pe = struct.unpack_from('<I', image, 0x3c)[0]
        sections, optional_size = struct.unpack_from('<H', image, pe + 6)[0], struct.unpack_from('<H', image, pe + 20)[0]
        optional = pe + 24
        section_align, file_align = struct.unpack_from('<II', image, optional + 32)
        table = [struct.unpack_from(metal_image.SECTION_HEADER, image, optional + optional_size + 40 * index)
                 for index in range(sections)]
        self.assertEqual([section[0].rstrip(b'\0') for section in table], [b'.text', b'.reloc', b'.bimg'])
        name, virtual_size, rva, raw_size, raw, *_, characteristics = table[2]
        self.assertEqual((virtual_size, characteristics), (len(content), 0x40000040))
        self.assertEqual((rva % section_align, raw % file_align, raw_size % file_align), (0, 0, 0))
        self.assertGreaterEqual(rva, table[1][2] + table[1][1])
        self.assertEqual(struct.unpack_from('<I', image, optional + 56)[0], rva + metal_image.align(len(content), section_align))
        self.assertEqual(image[raw:raw + len(content)], content)
        self.assertEqual(len(image), raw + raw_size)
        record = image.find(metal_image.STUB_MAGIC)
        text = table[0]
        record_rva = text[2] + record - text[4]
        offset, size = struct.unpack_from('<qQ', image, record + len(metal_image.STUB_MAGIC))
        self.assertEqual((record_rva + offset, size), (rva, len(content)))

    def test_stub_efi_refuses_a_stub_without_its_record_or_already_wrapped(self):
        with tempfile.TemporaryDirectory() as directory:
            disk = Path(directory) / 'disk.img'
            disk.write_bytes(b'\0' * 1024)
            with self.assertRaisesRegex(ValueError, 'payload record'):
                metal_image.stub_efi(self.stub(directory, b'\x90\xc3'), disk, Path(directory) / 'out.efi')
            metal_image.stub_efi(self.stub(directory), disk, Path(directory) / 'once.efi')
            with self.assertRaisesRegex(ValueError, 'already carries'):
                metal_image.stub_efi(Path(directory) / 'once.efi', disk, Path(directory) / 'twice.efi')

    def test_the_stub_source_carries_the_record_magic_the_image_step_looks_for(self):
        source = (TOOLS / 'efi-stub/src/main.rs').read_text()
        literal = re.search(r'magic: \*b"([^"]*)"', source).group(1).replace('\\0', '\0').encode()
        self.assertEqual(literal, metal_image.STUB_MAGIC)

    def test_esp_offset_reads_the_gpt(self):
        with tempfile.NamedTemporaryFile() as disk:
            disk.truncate(4 << 20)
            header = bytearray(92)
            header[:8] = b'EFI PART'
            struct.pack_into('<QII', header, 72, 2, 128, 128)
            disk.seek(512)
            disk.write(header)
            entry = bytearray(128)
            entry[:16] = uuid.UUID('ebd0a0a2-b9e5-4433-87c0-68b6b72699c7').bytes_le
            disk.seek(1024)
            disk.write(entry)
            entry[:16] = metal_image.ESP_TYPE.bytes_le
            struct.pack_into('<QQ', entry, 32, 2048, 4095)
            disk.write(entry)
            disk.flush()
            self.assertEqual(metal_image.esp_offset(disk.name), (2048 * 512, 2048 * 512))


class DefinitionTest(unittest.TestCase):
    def test_final_marker_skips_stub_milestones(self):
        catalog = {'stages': [{'name': 'Kernel entry point', 'marker': 'Kernel entry point reached'}]}
        metal = {'milestones': [
            {'id': 'first-light', 'bootShapes': ['ramdisk'], 'kernel': True, 'stages': {'x86_64': [
                'Kernel entry point', {'name': 'Kernel idle', 'marker': '[metal] kernel idle'}]}},
            {'id': 'smp', 'bootShapes': ['ramdisk'], 'kernel': True, 'stub': True, 'stages': {'x86_64': [
                {'name': 'Four CPUs', 'marker': '[smp] online=4 reported=4'}]}},
            {'id': 'first-userspace', 'bootShapes': ['ramdisk'], 'stub': True, 'stages': {'default': [
                {'name': 'Boot script completed', 'marker': '[init] Boot script completed'}]}}]}
        self.assertEqual(boot.final_marker(metal, 'default', catalog), ('[metal] kernel idle', 'contains'))
        metal['milestones'][2].pop('stub')
        self.assertEqual(boot.final_marker(metal, 'default', catalog), ('[init] Boot script completed', 'contains'))

    def test_final_marker_is_the_last_stage_of_the_newest_milestone_the_mode_measures(self):
        catalog = {'stages': [{'name': 'Kernel entry point', 'marker': 'Kernel entry point reached'}]}
        metal = {'milestones': [
            {'id': 'delivery', 'bootShapes': ['ramdisk'], 'kernel': True, 'stages': {'x86_64': [{'name': 'Handoff', 'host': 'handoff'}]}},
            {'id': 'first-light', 'bootShapes': ['ramdisk'], 'kernel': True, 'stages': {'x86_64': ['Kernel entry point']}},
            {'id': 'shell', 'bootShapes': ['ramdisk'], 'stages': {'shell': [{'name': 'Proof', 'marker': 'metal-console-ok 42'}]}}]}
        self.assertEqual(boot.final_marker(metal, 'default', catalog), ('Kernel entry point reached', 'contains'))
        self.assertEqual(boot.final_marker(metal, 'shell', catalog), ('metal-console-ok 42', 'contains'))
        self.assertIsNone(boot.final_marker({'milestones': [metal['milestones'][0]]}, 'default', catalog))

    def test_explicit_mode_terminal_precedes_later_kernel_milestones(self):
        definition = {'milestones': [
            {'bootShapes': ['ramdisk'], 'stages': {'default': [{'marker': 'INIT DONE|INIT COMPLETE', 'match': 'line'}]}},
            {'kernel': True, 'bootShapes': ['ramdisk'], 'stages': {'x86_64': [{'marker': 'NETWORK READY'}]}}]}
        self.assertEqual(boot.final_marker(definition, 'default', {}),
                         ('INIT DONE|INIT COMPLETE', 'line'))

    def test_boot_progress_key(self):
        self.assertEqual(boot.progress_key(None), (None, '', None))
        self.assertEqual(boot.progress_key({'LastState': 'OEM', 'OemLastState': 'No bootable devices.'}),
                         ('OEM', 'No bootable devices.', None))


class StagingPrerequisiteTest(unittest.TestCase):
    def test_missing_tool_reports_install_command_before_staging(self):
        import metal_root
        with patch.object(metal_root.shutil, 'which', return_value=None):
            with self.assertRaisesRegex(ValueError, 'missing prerequisite: debugfs .*install with: .*e2fsprogs'):
                metal_root.require_e2fsprogs('debugfs')

    def test_distribution_sbin_is_searched_when_it_is_not_on_path(self):
        import metal_root
        with patch.object(metal_root.shutil, 'which', side_effect=lambda p: p if p == '/usr/sbin/debugfs' else None):
            self.assertEqual(metal_root.require_e2fsprogs('debugfs'), ['/usr/sbin/debugfs'])


class MissingStagingToolCleanupTest(StateTest):
    def test_missing_debugfs_cancels_claimed_boot_and_cleans_resources(self):
        import metal_root
        args = SimpleNamespace(id='missing-tool-fixture', payload='image', mode='default',
                               target='main', task=None, commit=None, inject=None)
        with patch.object(m, 'load_site', return_value={}):
            driver = boot.Driver(args)

        def claim():
            driver.claimed = True
            driver.stage.mkdir(parents=True)

        with patch.object(driver, 'claim', side_effect=claim), \
                patch.object(driver, 'prepare_payload', side_effect=lambda: metal_root.stage_root(
                    driver.stage / 'root.img', 'default', None, {})), \
                patch.object(driver, 'pump_serial'), \
                patch.object(metal_root.shutil, 'which', return_value=None), \
                patch.object(m, 'clear_override') as clear, \
                patch.object(m, 'unstage') as unstage, \
                patch.object(m, 'sol_deactivate') as sol, \
                patch.object(m, 'release_lease') as release, \
                patch.object(boot.subprocess, 'run') as command:
            self.assertEqual(driver.run(), m.EXIT_CANCELLED)
        self.assertFalse(driver.stage.exists())
        clear.assert_called_once_with()
        unstage.assert_called_once_with(driver.id)
        sol.assert_called_once_with()
        release.assert_called_once_with(driver.id)
        command.assert_called_once_with(driver.tmux + ['kill-server'], capture_output=True)
        events = [json.loads(line) for line in (driver.dir / 'events.jsonl').read_text().splitlines()]
        self.assertTrue(any(event.get('event') == 'driver-error'
                            for event in events))
        self.assertEqual(int((driver.dir / 'exit-status').read_text()), m.EXIT_CANCELLED)


class RootStagingTest(unittest.TestCase):
    def test_screen_proof_staging_and_clear(self):
        import metal_root
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            tree = root / 'tree'
            (tree / 'etc/breenix').mkdir(parents=True)
            (tree / 'sbin').mkdir()
            (tree / 'sbin/suite-gpu').write_bytes(b'\x7fELFfixture')
            image = root / 'root.img'
            subprocess.run([self.mke2fs, '-q', '-t', 'ext2', '-d', str(tree), '-F', str(image), '4096'], check=True, capture_output=True)
            def read():
                return subprocess.run([self.debugfs, '-R', 'cat /etc/breenix/screen-proof', str(image)], capture_output=True).stdout
            metal_root.stage_root(image, 'suite', 'gpu', {}, screen_proof=True)
            self.assertEqual(read(), b'on\n')
            metal_root.stage_root(image, 'suite', 'gpu', {})
            self.assertEqual(read(), b'')

    def test_screen_known_stages_named_digests_and_clears_reused_root(self):
        import metal_root
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch); tree = root / 'tree'
            (tree/'etc/breenix').mkdir(parents=True); (tree/'sbin').mkdir()
            (tree/'sbin/suite-gpu').write_bytes(b'\x7fELFfixture')
            image = root/'root.img'
            subprocess.run([self.mke2fs, '-q', '-t', 'ext2', '-d', str(tree), '-F', str(image), '4096'], check=True, capture_output=True)
            def read(name):
                return subprocess.run([self.debugfs, '-R', 'cat /etc/breenix/'+name, str(image)], capture_output=True).stdout
            metal_root.stage_root(image, 'suite', 'gpu', {}, screen_proof=True,
                gt710_upload='http://fixture.invalid/upload', screen_known=dict(manifest='fixture/manifest.json', digests=['a'*64, 'b'*64]))
            self.assertEqual(read('screen-known'), ('a'*64+'\n'+'b'*64+'\n').encode())
            self.assertEqual(read('evidence-route'), b'http://fixture.invalid/upload\n')
            metal_root.stage_root(image, 'suite', 'gpu', {})
            self.assertEqual(read('screen-known'), b'')
            self.assertEqual(read('evidence-route'), b'')

    def test_numbered_operator_keys_are_validated_and_staged_in_order(self):
        import base64
        import metal_root
        def key(seed):
            blob = struct.pack('>I', 11) + b'ssh-ed25519' + struct.pack('>I', 32) + bytes([seed]) * 32
            return 'ssh-ed25519 ' + base64.b64encode(blob).decode() + ' fixture'
        with tempfile.TemporaryDirectory() as scratch:
            path = Path(scratch) / 'site.env'
            path.write_text("OPERATOR_USER=operator\nOPERATOR_UID=1000\nOPERATOR_PASSWORD_HASH='$6$salt$" + 'A' * 86
                            + "'\nOPERATOR_SSH_PUBLIC_KEY='" + key(1) + "'\nOPERATOR_SSH_PUBLIC_KEY_10='" + key(3)
                            + "'\nOPERATOR_SSH_PUBLIC_KEY_2='" + key(2) + "'\n")
            site = m.load_site(path)
        staged = metal_root.operator_account(site)
        self.assertEqual([line[4:] for line in staged.splitlines() if line.startswith('key ')],
                         [key(1), key(2), key(3)])
        for bad in ['', '-----BEGIN OPENSSH PRIVATE KEY-----', key(3).replace('ssh-ed25519 ', 'ssh-rsa ', 1)]:
            with self.assertRaises(ValueError):
                metal_root.operator_account(dict(site, OPERATOR_SSH_PUBLIC_KEY_10=bad))

    @classmethod
    def setUpClass(cls):
        import metal_root
        cls.mke2fs, cls.debugfs = metal_root.require_e2fsprogs('mke2fs', 'debugfs')

    def test_modes_and_guest_site_are_read_back_from_the_staged_image(self):
        import metal_root
        mke2fs, debugfs = self.mke2fs, self.debugfs
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            tree = root / 'tree'
            (tree / 'sbin').mkdir(parents=True)
            (tree / 'etc/breenix').mkdir(parents=True)
            (tree / 'bin').mkdir()
            for program in ('getty', 'login'):
                (tree / 'bin' / program).write_bytes(b'\x7fELFfixture')
            (tree / 'sbin/probe').write_bytes(b'\x7fELFprobe')
            (tree / 'sbin/init').write_bytes(b'\x7fELFfixture')
            (tree / 'sbin/suite-smoke').write_bytes(b'\x7fELFsuite')
            (tree / 'sbin/suite-time').write_bytes(b'\x7fELFsuite')
            (tree / 'sbin/suite-ui-testing').write_bytes(b'\x7fELFsuite')
            image = root / 'root.img'
            subprocess.run([mke2fs, '-q', '-t', 'ext2', '-d', str(tree), '-F', str(image), '4096'],
                           check=True, capture_output=True)
            site = {'GUEST_FETCH_URL': 'fixture-value', 'IDRAC_PASSWORD': 'private-fixture',
                    'SNTP_SERVERS': '192.0.2.123 time.example.invalid',
                    'CONSOLE_USER': 'root', 'CONSOLE_PASSWORD': 'fixture_password_only_12345',
                    'CONSOLE_IDENTITY_KEY': 'ab' * 32}
            helper = console_hash_helper(TOOLS.parents[1])
            prep_message = ('Missing or stale console hash helper: run scripts/build-host-test-tools.sh '
                            '(CONSOLE_HASH_HELPER may select an existing executable)')
            self.assertTrue(helper and Path(helper).is_file() and os.access(helper, os.X_OK),
                            prep_message)
            hasher = Path(helper)
            if 'CONSOLE_HASH_HELPER' not in os.environ:
                source = Path(__file__).resolve().parents[1] / 'scripts/metal/sha512-crypt.rs'
                self.assertGreaterEqual(hasher.stat().st_mtime_ns, source.stat().st_mtime_ns,
                                        prep_message)
            # A tests boot's root is a default boot's: the testing kernel does not read the target.
            for mode, suite, expected in [('default', None, 'default'), ('shell', None, 'shell'),
                                          ('suite', 'smoke', 'suite smoke hostkeys host-channel'), ('tests', None, 'default')]:
                facts = metal_root.stage_root(image, mode, suite, site, hasher=hasher)
                self.assertEqual(facts['siteFields'], 1)
                def read(name):
                    return subprocess.run([debugfs, '-R', 'cat /etc/breenix/' + name, str(image)],
                                          check=True, capture_output=True).stdout.decode()
                self.assertEqual(read('boot-target'), expected + '\n')
                self.assertEqual(read('site.env'), 'FETCH_URL=fixture-value\n')
                self.assertEqual(read('sntp-servers'), '192.0.2.123\ntime.example.invalid\n')
                if mode == 'default':
                    self.assertTrue(read('../shadow').startswith('root:$6$'))
            subprocess.run(['bash', str(TOOLS.parent / 'write-boot-target.sh'), str(image), '--desktop'],
                           check=True, capture_output=True)
            self.assertEqual(read('boot-target'), 'desktop\n')
            metal_root.stage_root(image, 'suite', 'ui-testing', site, hasher=hasher, gt710_upload='http://fixture.invalid/route')
            self.assertEqual(read('evidence-route'), 'http://fixture.invalid/route\n')
            probe_site = dict(site, BOOT_URL='http://fixture.invalid/breenix/boot.img')
            metal_root.stage_root(image, 'probe', None, probe_site)
            self.assertEqual(read('boot-target'), 'probe\n')
            self.assertIn('METAL_FETCH_URL=http://fixture.invalid/breenix/probe.bin\n', read('site.env'))
            config = subprocess.run([debugfs, '-R', 'stat /etc/resolv.conf', str(image)],
                                    check=True, capture_output=True).stdout.decode()
            self.assertIn('/proc/net/pnp', config)
            # Exercise the deployed layout, outside the repository's scripts directory.
            package = root / 'deployed'
            package.mkdir()
            shutil.copyfile(TOOLS / 'metal_root.py', package / 'metal_root.py')
            shutil.copyfile(TOOLS.parent / 'write-boot-target.sh', package / 'write-boot-target.sh')
            spec = importlib.util.spec_from_file_location('deployed_root', package / 'metal_root.py')
            deployed = importlib.util.module_from_spec(spec)
            spec.loader.exec_module(deployed)
            facts = deployed.stage_root(image, 'default', None, site, hasher=hasher)
            self.assertEqual(read('boot-target'), 'default\n')
            self.assertEqual(facts['writerSha256'], hashlib.sha256(
                (TOOLS.parent / 'write-boot-target.sh').read_bytes()).hexdigest())
            with self.assertRaises(ValueError):
                metal_root.stage_root(image, 'suite', 'absent', site)
            with self.assertRaises(ValueError):
                metal_root.stage_root(image, 'default', None, {'GUEST_PASSWORD': 'fixture'})
            # Several suites: the first is the boot target, the list is beside it, each binary is on the root.
            metal_root.stage_root(image, 'suite', 'smoke,time', site)
            self.assertEqual(read('boot-target'), 'suite smoke hostkeys host-channel\n')
            self.assertEqual(read('suite-sequence'), 'smoke,time\n')
            with self.assertRaises(ValueError):
                metal_root.stage_root(image, 'suite', 'smoke,absent', site)
            metal_root.stage_root(image, 'suite', 'time', site)
            self.assertEqual(read('boot-target'), 'suite time hostkeys host-channel\n')
            self.assertEqual(read('suite-sequence'), '')
            # install-persistent's userland carries the operator's account; ordinary staging removes it.
            import base64
            blob = struct.pack('>I', 11) + b'ssh-ed25519' + struct.pack('>I', 32) + bytes(range(32))
            line = 'ssh-ed25519 ' + base64.b64encode(blob).decode() + ' operator@boot-host'
            hashed = '$6$rounds=100000$fixturesalt$' + 'A' * 86
            account = dict(site, OPERATOR_USER='operator', OPERATOR_SSH_PUBLIC_KEY=line, OPERATOR_UID='1000',
                           OPERATOR_PASSWORD_HASH=hashed)
            operator = metal_root.operator_account(account)
            self.assertEqual(operator, 'user operator\nuid 1000\npassword ' + hashed + '\nkey ' + line + '\n')
            # A users suite boot's fixture names the account and key only.
            self.assertEqual(metal_root.operator_fixture(account), 'user operator\nkey ' + line + '\n')
            facts = metal_root.stage_root(image, 'default', None, site, hasher=hasher, operator=operator)
            self.assertEqual(read('operator-account'), operator)
            self.assertEqual(facts['operatorAccountSha256'], hashlib.sha256(operator.encode()).hexdigest())
            stat = subprocess.run([debugfs, '-R', 'stat /etc/breenix/operator-account', str(image)],
                                  check=True, capture_output=True).stdout.decode()
            self.assertIn('Mode:  0600', stat)
            metal_root.stage_root(image, 'default', None, site, hasher=hasher)
            self.assertEqual(read('operator-account'), '')
            for bad in ['', '-----BEGIN OPENSSH PRIVATE KEY-----', 'command="true" ' + line,
                        line.replace('ssh-ed25519 ', 'ssh-rsa ', 1), 'ssh-ed25519 !!notbase64']:
                with self.assertRaises(ValueError):
                    metal_root.operator_account(dict(account, OPERATOR_SSH_PUBLIC_KEY=bad))
            for bad in ['', 'root', 'Operator', 'a:b', 'x' * 33]:
                with self.assertRaises(ValueError):
                    metal_root.operator_account(dict(account, OPERATOR_USER=bad))
            for bad in ['', '999', '01000', '+1000', '60001', 'x']:
                with self.assertRaises(ValueError):
                    metal_root.operator_account(dict(account, OPERATOR_UID=bad))
            # A password, or a hash of another scheme or shape, is refused: the site holds a SHA-512-crypt hash.
            for bad in ['', 'a-password', '$1$salt$hash', '!', hashed[:-1], hashed.replace('fixturesalt', 'a salt')]:
                with self.assertRaises(ValueError):
                    metal_root.operator_account(dict(account, OPERATOR_PASSWORD_HASH=bad))
            with self.assertRaises(ValueError):
                metal_root.operator_account(site)

    def test_install_boot_stages_probe_and_the_install_record_and_names_what_will_be_written(self):
        import metal_root
        mke2fs, debugfs = self.mke2fs, self.debugfs
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            tree = root / 'tree'
            (tree / 'sbin').mkdir(parents=True)
            (tree / 'etc/breenix').mkdir(parents=True)
            (tree / 'sbin/probe').write_bytes(b'\x7fELFprobe')
            image = root / 'root.img'
            subprocess.run([mke2fs, '-q', '-t', 'ext2', '-d', str(tree), '-F', str(image), '4096'],
                           check=True, capture_output=True)
            site = {'BOOT_URL': 'http://fixture.invalid/breenix/boot.img'}
            facts = metal_root.stage_root(image, 'probe', None, site, install='20261017T000013Z-metal')
            data = image.read_bytes()
            record = b'BREENIX-STORAGE 1\ninstall-root 20261017T000013Z-metal\n'
            self.assertEqual(data[:512], record + bytes(512 - len(record)))
            write = facts['diskWrite']
            self.assertEqual((write['installedBy'], write['lba'], write['bytes']),
                             ('20261017T000013Z-metal', 0, len(data)))
            self.assertEqual(write['sha256AfterRecord'], hashlib.sha256(data[512:]).hexdigest())
            root_record = metal_root.root_record('20261017T000013Z-metal', len(data), write['sha256AfterRecord'])
            self.assertEqual(write['rootRecordSha256'], hashlib.sha256(root_record).hexdigest())
            self.assertEqual(root_record[:18], b'BREENIX-STORAGE 1\n')
            # The filesystem is untouched by the record, and a second install request is refused.
            target = subprocess.run([debugfs, '-R', 'cat /etc/breenix/boot-target', str(image)],
                                    check=True, capture_output=True).stdout
            self.assertEqual(target, b'probe\n')
            with self.assertRaises(ValueError):
                metal_root.write_install_record(image, '20261017T000014Z-metal')
            with self.assertRaises(ValueError):
                metal_root.install_record('bad/id')


class MilestoneScoreTest(StateTest):
    def test_default_desktop_requires_composited_terminal_prompt(self):
        import metal_score
        root = TOOLS.parents[1]
        directory = m.STATE / 'boot'
        for name in ('docs/metal/boot-path.json',
                     'tools/breenix-runs/Sources/BreenixRuns/Resources/boot-stages-x86_64.json'):
            dest = directory / 'definition' / name
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(root / name, dest)
        definition_path = directory / 'definition/docs/metal/boot-path.json'
        definition = json.loads(definition_path.read_text())
        desktop = next(item for item in definition['milestones'] if item['id'] == 'desktop')
        stages = desktop['stages']['default']
        marker = '[bwm] terminal prompt read back:'
        if not any(stage.get('marker') == marker for stage in stages):
            stages.append({'name': 'Terminal prompt read back in a composited frame', 'marker': marker})
        m.write_json(definition_path, definition)
        m.write_json(directory / 'run.json', {'mode': 'default'})
        (directory / 'events.jsonl').write_text('')
        # Selected guest lines from retained boot 20261112T022539Z-metal.
        capture = [
            '[init] desktop services started',
            '[bwm] Breenix Window Manager starting... (v2-chromeless-skip)',
            '[bterm] starting',
            '[bterm] first frame presented: 750x550',
            '[bwm] first frame read back: 4096000 pixels exact',
            '[bwm] desktop fills the scanout: resource 286 2560x1600 bound (GPU core mode 1, 2560x1600), composed 2560x1600, UI scale 2; taskbar rows 0..56 at (0,0) and (2559,55), background at (2559,56); app bar rows 1528..1600 at (0,1528) and (2559,1599), background at (2559,1527); 6 pixels exact',
            '[bwm] composited client frame: window 1 on screen, 4096000 pixels exact',
        ]
        prompt = marker + ' window 1, commit 2, 4096000 pixels exact, row 0 text "bsh /> "'
        cases = [
            ([], False, 'no terminal prompt evidence'),
            ([prompt], True, None),
            ([prompt.replace('bsh />', 'wrong')], False, 'no terminal prompt evidence'),
            ([prompt, '[bwm] terminal prompt check FAILED: window 1: empty'], False, 'desktop startup self-check failed'),
            ([prompt, '[bwm] client frame check FAILED: window 1: mismatch'], False, 'desktop startup self-check failed'),
            ([prompt, '[bwm] first frame check FAILED: mismatch'], False, 'desktop startup self-check failed'),
        ]
        for extra, passed, reason in cases:
            with self.subTest(extra=extra):
                (directory / 'serial.txt').write_text('\n'.join(capture + extra))
                result = metal_score.score(directory)['milestones']['desktop']
                self.assertEqual(result['passed'], passed)
                self.assertEqual(result.get('reason'), reason)

    def test_scores_only_measurable_shapes_and_still_rejects_missing_stages(self):
        import metal_score
        root = TOOLS.parents[1]
        directory = m.STATE / 'boot'
        directory.mkdir()
        for name in ('docs/metal/boot-path.json',
                     'tools/breenix-runs/Sources/BreenixRuns/Resources/boot-stages-x86_64.json'):
            dest = directory / 'definition' / name
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(root / name, dest)
        (directory / 'serial.txt').write_text('')
        (directory / 'events.jsonl').write_text('')
        for disk, measured, excluded in [
            ('install', 'disk-io', 'disk-filesystem'),
            ('root', 'disk-filesystem', 'disk-io'),
        ]:
            m.write_json(directory / 'run.json', {'disk': disk, 'mode': 'probe'})
            verdict = metal_score.score(directory)
            self.assertIn(measured, verdict['milestones'])
            self.assertNotIn(excluded, verdict['milestones'])
            self.assertFalse(verdict['milestones'][measured]['passed'])
            if disk == 'root':
                self.assertNotIn('ramdisk-root', verdict['milestones'])

    def test_sol_console_scores_every_automated_stage_and_requires_screen_readback(self):
        import metal_score
        root = TOOLS.parents[1]
        directory = m.STATE / 'boot'
        for name in ('docs/metal/boot-path.json',
                     'tools/breenix-runs/Sources/BreenixRuns/Resources/boot-stages-x86_64.json'):
            dest = directory / 'definition' / name
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(root / name, dest)
        (directory / 'events.jsonl').write_text('')
        m.write_json(directory / 'run.json', {'mode': 'console', 'input': 'sol'})
        lines = ['[usb] boot keyboard attached: port=2', '[usb] boot keyboard detached: port=2',
                 '[usb] boot keyboard attached: port=2', '[init] getty on the console', 'Breenix login: root',
                 'Login incorrect', 'metal-login-ok 42', 'fbcon check: shadow and screen identical, 9 glyph cells',
                 'fbcon row: metal-login-ok 42', '[init] console session ended; restarting getty', 'Breenix login: ']
        captures = [(lines, 3, 8, False)]
        for index in range(len(lines)):
            # Without the first prompt, the prompt after logout is the first one, and the stages after it go unreached.
            login_reached = 2 if index == 4 else 7 if index >= 3 else 8
            captures.append((lines[:index] + lines[index + 1:],
                             (1 if index == 0 else 2) if index < 3 else 3, login_reached, True))
        captures.append((lines[:7] + [lines[8], lines[7]] + lines[9:], 3, 7, True))
        # After logout only getty's own prompt line counts, not a line that contains its text.
        captures.append((lines[:10] + ['status: waiting for Breenix login: '], 3, 7, True))
        # A key echoed onto the prompt's line keeps the prompt at the line's start.
        captures.append((lines[:10] + ['Breenix login: x'], 3, 8, False))
        for capture, usb_reached, login_reached, short in captures:
            with self.subTest(capture=capture):
                (directory / 'serial.txt').write_text('\n'.join(capture))
                verdict = metal_score.score(directory)
                console = {name: verdict['milestones'][name] for name in ('usb-keyboard', 'console-login')}
                self.assertEqual(console['usb-keyboard'],
                                 {'reached': usb_reached, 'total': 3, 'passed': usb_reached == 3})
                self.assertEqual(console['console-login'],
                                 {'reached': login_reached, 'total': 8, 'passed': login_reached == 8})
                self.assertEqual(metal_score.falls_short({'captureComplete': True, 'milestones': console}), short)



class ModeApplicabilityTest(StateTest):
    def setUp(self):
        super().setUp()
        root = TOOLS.parents[1]
        self.definition = json.loads((root / 'docs/metal/boot-path.json').read_text())
        self.fbcon = next(item for item in self.definition['milestones'] if item['id'] == 'fb-console')

    def test_window_manager_done_satisfies_suite_finished_stage(self):
        stage = next(item for item in self.definition['milestones'] if item['id'] == 'suite-finished')
        marker = stage['stages']['suite'][0]['marker']
        self.assertTrue(boot.marker_matches((marker, 'contains'),
            f'SUITE window-manager DONE passed=9 failed={WM_CASES - 9} skipped=0 total={WM_CASES}'))

    def test_ui_testing_done_satisfies_suite_finished_stage(self):
        stage = next(item for item in self.definition['milestones'] if item['id'] == 'suite-finished')
        marker = stage['stages']['suite'][0]['marker']
        self.assertTrue(boot.marker_matches((marker, 'contains'),
            'SUITE ui-testing DONE passed=18 failed=188 skipped=0 total=206'))

    def test_rust_host_done_satisfies_suite_finished_stage(self):
        stage = next(item for item in self.definition['milestones'] if item['id'] == 'suite-finished')
        marker = stage['stages']['suite'][0]['marker']
        self.assertTrue(boot.marker_matches((marker, 'contains'),
            'SUITE rust-host DONE passed=4 failed=0 skipped=0 total=4'))

    def test_rustc_done_satisfies_suite_finished_stage(self):
        stage = next(item for item in self.definition['milestones'] if item['id'] == 'suite-finished')
        marker = stage['stages']['suite'][0]['marker']
        self.assertTrue(boot.marker_matches((marker, 'contains'),
            'SUITE rustc DONE passed=3 failed=0 skipped=0 total=3'))

    def test_cargo_and_d1_done_satisfy_suite_finished_stage(self):
        stage = next(item for item in self.definition['milestones'] if item['id'] == 'suite-finished')
        marker = stage['stages']['suite'][0]['marker']
        for suite, total in (('cargo', 2), ('d1', 7)):
            with self.subTest(suite=suite):
                self.assertTrue(boot.marker_matches((marker, 'contains'),
                    f'SUITE {suite} DONE passed={total} failed=0 skipped=0 total={total}'))

    def test_cxx_runtime_done_satisfies_suite_finished_stage(self):
        stage = next(item for item in self.definition['milestones'] if item['id'] == 'suite-finished')
        marker = stage['stages']['suite'][0]['marker']
        self.assertTrue(boot.marker_matches((marker, 'contains'),
            'SUITE cxx-runtime DONE passed=3 failed=0 skipped=0 total=3'))

    def test_llvm_done_satisfies_suite_finished_stage(self):
        stage = next(item for item in self.definition['milestones'] if item['id'] == 'suite-finished')
        marker = stage['stages']['suite'][0]['marker']
        self.assertTrue(boot.marker_matches((marker, 'contains'),
            'SUITE llvm DONE passed=2 failed=0 skipped=0 total=2'))

    def test_definition_and_driver_measure_fbcon_only_when_console_keeps_screen(self):
        import metal_score
        fb_markers = [(stage['marker'], 'contains') for stage in self.fbcon['stages']['x86_64']]
        self.assertEqual(len(fb_markers), 4)
        for shape in ('ramdisk', 'install', 'disk-root', 'persistent'):
            for mode in self.definition['modes']:
                with self.subTest(shape=shape, mode=mode):
                    applies = mode in ('shell', 'console', 'persistent')
                    self.assertEqual(metal_score.measures(self.fbcon, shape, mode), applies)
                    groups = boot.measured_stages({'milestones': [self.fbcon], 'gateArch': 'x86_64'},
                                                  mode, {}, shape)
                    self.assertEqual(groups, [fb_markers] if applies else [])

    def test_default_desktop_catalog_and_other_modes(self):
        import copy
        catalog = json.loads((TOOLS.parents[1] / 'tools/breenix-runs/Sources/BreenixRuns/Resources/boot-stages-x86_64.json').read_text())
        milestones = self.definition['milestones']
        first = next(item for item in milestones if item['id'] == 'first-userspace')
        desktop = next(item for item in milestones if item['id'] == 'desktop')
        self.assertEqual(milestones.index(desktop), milestones.index(first) + 1)
        first_group = [(s, 'contains') for s in (
            '[init] Breenix init starting (PID 1)', '[init] Boot script completed')]
        desktop_group = [(s, 'contains') for s in (
            '[init] desktop services started', '[bwm] Breenix Window Manager starting',
            '[bwm] first frame read back:', '[bwm] desktop fills the scanout:',
            '[bwm] composited client frame:', '[bwm] terminal prompt read back:')]
        groups = boot.measured_stages(self.definition, 'default', catalog)
        self.assertIn(first_group, groups)
        self.assertIn(desktop_group, groups)
        self.assertLess(groups.index(first_group), groups.index(desktop_group))
        self.assertEqual(boot.final_marker(self.definition, 'default', catalog), desktop_group[-1])
        self.assertNotIn([(s['marker'], 'contains') for s in self.fbcon['stages']['x86_64']], groups)

        # Reconstruct main's two changed entries and compare the actual resolved modes.
        baseline = copy.deepcopy(self.definition)
        baseline['milestones'] = [m for m in baseline['milestones'] if m['id'] != 'desktop']
        old_first = next(m for m in baseline['milestones'] if m['id'] == 'first-userspace')
        old_first['stages']['default'] = copy.deepcopy(old_first['stages']['persistent'])
        old_fb = next(m for m in baseline['milestones'] if m['id'] == 'fb-console')
        old_fb['bootModes'].insert(0, 'default')
        for shape in ('ramdisk', 'install', 'disk-root', 'persistent'):
            for mode in ('persistent', 'console', 'shell'):
                with self.subTest(shape=shape, mode=mode):
                    self.assertEqual(boot.measured_stages(self.definition, mode, catalog, shape),
                                     boot.measured_stages(baseline, mode, catalog, shape))
                    self.assertEqual(boot.final_marker(self.definition, mode, catalog, shape),
                                     boot.final_marker(baseline, mode, catalog, shape))

    def test_final_marker_skips_mode_excluded_kernel_milestone(self):
        definition = {'gateArch': 'x86_64', 'milestones': [
            {'kernel': True, 'bootShapes': ['ramdisk'],
             'stages': {'x86_64': [{'marker': 'kernel ready'}]}}, self.fbcon]}
        self.assertEqual(boot.final_marker(definition, 'probe', {}), ('kernel ready', 'contains'))
        self.assertEqual(boot.final_marker(definition, 'shell', {}),
                         ('[fbcon] screen read back identical: ', 'contains'))

    def test_scorer_omits_inapplicable_milestone_and_keeps_four_stage_requirement(self):
        import metal_score
        directory = m.STATE / 'boot'
        definition = directory / 'definition'
        path = definition / 'docs/metal/boot-path.json'
        path.parent.mkdir(parents=True)
        m.write_json(path, {'gateArch': 'x86_64', 'milestones': [self.fbcon]})
        catalog = definition / 'tools/breenix-runs/Sources/BreenixRuns/Resources/boot-stages-x86_64.json'
        catalog.parent.mkdir(parents=True)
        m.write_json(catalog, {'stages': []})
        (directory / 'events.jsonl').write_text('')
        stages = self.fbcon['stages']['x86_64']
        for disk in (None, 'install', 'root', 'persistent'):
            for mode in self.definition['modes']:
                for count in (2, 4):
                    with self.subTest(disk=disk, mode=mode, count=count):
                        m.write_json(directory / 'run.json', {'disk': disk, 'mode': mode})
                        (directory / 'serial.txt').write_text('\n'.join(stage['marker'] for stage in stages[:count]))
                        verdict = metal_score.score(directory)
                        applies = mode in ('shell', 'console', 'persistent')
                        self.assertEqual(verdict['milestones'], {'fb-console': {
                            'reached': count, 'total': 4, 'passed': count == 4}} if applies else {})
                        self.assertEqual(metal_score.falls_short(verdict), applies and count < 4)


class DriverTest(StateTest):
    def test_screen_proof_deadline_and_record(self):
        d = self.driver
        d.args.mode, d.args.suite = 'suite', 'gpu,breengel'
        manifest = boot.intent_manifest
        page_counts = manifest.counts(modes=manifest.R240_GPU_MODES)
        hold_ms = manifest.hold_ms()
        base_seconds = {'gpu': 420, 'breengel': 900, 'ui-testing': 1800}
        for name in sorted(page_counts.keys() | base_seconds.keys()):
            pages = page_counts.get(name, 0)
            with self.subTest(suite=name, pages=pages):
                base = base_seconds[name]
                d.args.screen_proof = False
                self.assertEqual(boot.mode_deadline_seconds(d.args, name), base)
                d.args.screen_proof = True
                allowance = ceil(pages * hold_ms * 1.25 / 1000)
                self.assertEqual(boot.mode_deadline_seconds(d.args, name), base + allowance)
        d.args.target, d.args.commit, d.args.task = 'main', '', ''
        d.dir.rmdir()
        d.create_record()
        self.assertIs(m.read_json(d.dir / 'run.json')['screenProof'], True)
        d.args.screen_proof = False
        shutil.rmtree(d.dir)
        d.create_record()
        self.assertNotIn('screenProof', m.read_json(d.dir / 'run.json'))

    def test_screen_proof_session_is_refused(self):
        run = load_script('metal-run')
        args = SimpleNamespace(suite=None, mode='console', payload='image', inject=None, input=None,
                               session=True, screen_proof=True)
        with self.assertRaisesRegex(SystemExit, 'screen-proof'):
            run.boot(args)

    def test_screen_proof_cli_reaches_driver(self):
        run = load_script('metal-run')
        args = run.argument_parser().parse_args(['boot', '--suite', 'gpu', '--screen-proof'])
        with patch.object(run, 'host_env', return_value={}), \
             patch.object(run, 'resolve', return_value='a' * 40), \
             patch.object(run, 'resolve_suites', return_value='gpu'), \
             patch.object(run, 'in_metal', return_value=SimpleNamespace(returncode=1, stdout='', stderr='fixture')) as remote:
            self.assertEqual(run.boot(args), 1)
        self.assertIn('--screen-proof', remote.call_args.args)

    def test_screen_known_manifest_reaches_driver_and_run_record(self):
        run = load_script('metal-run')
        manifest = self.driver.dir/'candidates.json'
        manifest.write_text(json.dumps(dict(version=1, rows=[dict(sha256='a'*64)])))
        args = run.argument_parser().parse_args(['boot', '--suite', 'gpu', '--screen-proof', '--screen-known', str(manifest)])
        with patch.object(run, 'host_env', return_value={}), \
             patch.object(run, 'resolve', return_value='a'*40), \
             patch.object(run, 'resolve_suites', return_value='gpu'), \
             patch.object(run, 'in_metal', return_value=SimpleNamespace(returncode=1, stdout='', stderr='fixture')) as remote:
            self.assertEqual(run.boot(args), 1)
        command = remote.call_args.args
        known = json.loads(command[command.index('--screen-known-json') + 1])
        self.assertEqual(known, dict(manifest=str(manifest.resolve()), sha256=hashlib.sha256(manifest.read_bytes()).hexdigest(), digests=['a'*64]))
        self.driver.args.screen_known_json = known
        self.driver.args.screen_proof = True
        self.driver.args.target, self.driver.args.commit, self.driver.args.task = 'main', '', ''
        manifest.unlink(); self.driver.dir.rmdir(); self.driver.create_record()
        self.assertEqual(m.read_json(self.driver.dir/'run.json')['screenKnown'], known)

    def test_screen_proof_start_sets_breengel_deadline_origin(self):
        d = self.driver
        d.args.mode, d.args.suite, d.args.screen_proof = 'suite', 'breengel', True
        d.on_line('SUITE breengel START cases=401 pace_ms=50 screen_proof=on', observed_at=130)
        self.assertEqual(d.suite_name, 'breengel')
        self.assertEqual(d.suite_started, 130)

    def setUp(self):
        super().setUp()
        self.args = SimpleNamespace(id='20261017T000009Z-metal', mode='default', payload='image',
                                    inject=None, serve_as=None, content_type=None, no_wait=False)
        with patch.object(m, 'load_site', return_value={}):
            self.driver = boot.Driver(self.args)
        self.driver.dir.mkdir(parents=True)
        self.driver.event = Mock()
        self.driver.phase = Mock()
        self.driver.t0 = 100

    def finish(self, call, status):
        with self.assertRaises(boot.Finish) as raised:
            call()
        self.assertEqual(raised.exception.status, status)
        return raised.exception

    def test_unexpected_manager_answers_force_off_before_kernel_dispatch(self):
        for payload in ('image', 'persistent-export', 'reclaim-ext2'):
            reports = ('lab answered: nothing (no query URL is configured)',
                       'lab answered: test another-boot',
                       f'lab answered: busy {self.args.id}',
                       f'lab answered: persistent {self.args.id} current',
                       'menu: Starting Breenix in 5 s; any key stops the countdown.',
                       'menu: Starting the previous kernel in 5 s; any key stops the countdown.',
                       'menu: Starting the ext2 rescue in 5 s; any key stops the countdown.',
                       'booting rescue ' + 'a' * 40,
                       'installed configuration unavailable; trying existing slots before returning to firmware',
                       'booting current ' + 'a' * 40,
                       'booting previous ' + 'b' * 40)
            for index, report in enumerate(reports):
                with self.subTest(payload=payload, report=report):
                    args = SimpleNamespace(**vars(self.args))
                    args.payload, args.target, args.commit, args.task = payload, 'main', 'a' * 40, None
                    args.nmi = True
                    with patch.object(m, 'load_site', return_value={}):
                        d = boot.Driver(args)
                    d.dir = self.driver.dir / f'fixture-{payload}-{index}'

                    def serial_watch():
                        raw = d.dir / 'serial.raw'
                        raw.write_text(f'breenix-manager: lab answered: test {d.id}\n'
                                       'breenix-manager: menu: Starting the test loop in 3 s; '
                                       'a key does not cancel it.\n')
                        d.pump_serial()
                        with raw.open('a') as serial:
                            serial.write(f'breenix-manager: {report}\n{boot.HANDOFF_LINE}\n')
                        d.pump_serial()
                        raise boot.Finish(m.EXIT_SHORT, 'the serial watcher kept running')

                    def force_off(*, immediate=False):
                        self.assertTrue(immediate)
                        self.assertIsNone(d.kernel_started)
                        self.assertNotIn('"event": "decided"', (d.dir / 'events.jsonl').read_text())
                        return True

                    with patch.multiple(d, claim=Mock(), prepare_payload=Mock(), preflight=Mock(),
                                        do_stage=Mock(), start_console=Mock(), cleanup=Mock(),
                                        power_on=Mock(side_effect=lambda: setattr(d, 't0', 100)),
                                        watch=serial_watch), \
                         patch.object(m, 'force_off_and_wait', side_effect=force_off) as off, \
                         patch.object(boot, 'NMI_CAPTURE_SECONDS', 0), \
                         patch.object(m, 'rf') as management:
                        self.assertEqual(d.run(), m.EXIT_DELIVERY)
                    off.assert_called_once_with(immediate=True)
                    management.assert_not_called()
                    entry = m.read_json(d.dir / 'run.json')['bootManagerAbort']
                    self.assertEqual(entry['line'], f'breenix-manager: {report}')
                    self.assertEqual(entry['action'], 'ForceOff')
                    self.assertTrue(entry['powerOffConfirmed'])

    def test_unavailable_native_upload_route_refuses_before_console_or_power_on(self):
        import gt710_upload
        self.driver.create_record = self.driver.claim = self.driver.prepare_payload = Mock()
        self.driver.preflight = self.driver.cleanup = Mock()
        self.driver.power_off = Mock(return_value=True)
        self.driver.start_console = Mock()
        self.driver.power_on = Mock()
        self.driver.watch = Mock(side_effect=RuntimeError('boot passed missing upload readiness'))
        with patch.object(gt710_upload, 'check_ready', side_effect=ValueError('stale HTTP service'), create=True):
            self.assertEqual(self.driver.run(), m.EXIT_DELIVERY)
        self.driver.start_console.assert_not_called()
        self.driver.power_on.assert_not_called()

    def test_shell_sends_challenge_once_at_partial_prompt_and_requires_whole_answer(self):
        d = self.driver
        d.args.mode = 'shell'
        d.final_marker = ('metal-console-ok 42', 'line')
        d.on_line('metal-console-ok 42')  # unsolicited text is not an answer
        raw = d.dir / 'serial.raw'
        d.on_line('[init] shell ready')
        raw.write_bytes(b'bsh /> ')
        with patch.object(boot.subprocess, 'run') as send:
            d.pump_serial()
            self.assertTrue(d.shell_sent)
            self.assertEqual(send.call_count, 2)
            self.assertIn('print("metal-console-ok", 6*7)', send.call_args_list[0].args[0])
            d.pump_serial()
            self.assertEqual(send.call_count, 2)
        d.on_line('print("metal-console-ok", 6*7)')
        d.on_line('bsh /> metal-console-ok 42')
        self.finish(lambda: d.on_line('metal-console-ok 42'), m.EXIT_DONE)

    def test_install_records_a_verified_write_only_when_the_kernel_reports_the_staged_bytes(self):
        d = self.driver
        d.args.mode, d.args.disk, d.args.commit = 'probe', 'install', 'c' * 40
        d.delivery['root'] = {'diskWrite': {'installedBy': d.id, 'lba': 0, 'bytes': 1024, 'sha256AfterRecord': 'a' * 64}}
        self.finish(lambda: d.on_line('[storage] read back identical: 1024 bytes, sha256 after the record sector ' + 'b' * 64 + ' (3 ms)', observed_at=1), m.EXIT_SHORT)
        self.assertIsNone(m.read_json(m.STATE / 'disk.json'))
        d.event.assert_called_with('disk-write-verified', observed_at=1, match=False, bytes=1024)
        d.seen.discard('disk-write')
        d.on_disk_line('[storage] read back identical: 1024 bytes, sha256 after the record sector ' + 'a' * 64 + ' (3 ms)', 2)
        installed = m.read_json(m.STATE / 'disk.json')
        self.assertEqual((installed['installedBy'], installed['commit'], installed['verifiedAt']), (d.id, 'c' * 40, 2))

    def test_disk_root_boot_checks_the_record_against_the_last_install(self):
        d = self.driver
        d.args.mode, d.args.disk = 'probe', 'root'
        d.delivery['diskRoot'] = {'installedBy': '20261017T000013Z-metal', 'bytes': 1024, 'sha256AfterRecord': 'a' * 64}
        d.on_disk_line('[storage] root record: installed by boot 20261017T000013Z-metal, 1024 bytes, sha256 ' + 'a' * 64, 3)
        d.event.assert_called_with('disk-root-record', observed_at=3, matchesLastInstall=True,
                                   installedBy='20261017T000013Z-metal')

    def test_truncated_storage_prefix_cannot_complete_a_boot(self):
        d = self.driver
        d.args.disk = 'install'
        d.final_marker = ('[storage] read back identical: ', 'contains')
        d.on_line('[storage] read back identical: truncated')
        self.assertFalse(d.completion_reported)

    def test_disk_root_stages_the_requested_build_before_assembling_the_payload(self):
        d = self.driver
        d.args.disk, d.args.commit = 'root', 'b' * 40
        inputs = d.stage / 'inputs'
        inputs.mkdir(parents=True)
        (inputs / 'ready').touch()
        m.write_json(inputs / 'build.json', {'commit': d.args.commit, 'profile': 'production', 'features': []})
        with patch.object(boot.metal_image, 'extract_esp', return_value={}), \
             patch.object(boot.metal_disk, 'stage', side_effect=ValueError('changed build')) as stage:
            with self.assertRaisesRegex(ValueError, 'changed build'):
                d.prepare_payload()
        self.assertEqual(stage.call_args.args[3], d.args.commit)
        self.assertNotIn('diskRoot', d.delivery)

    def test_disk_mismatch_rejects_the_boot_before_prefix_completion(self):
        d = self.driver
        for action, line in [
            ('install', '[storage] read back identical: 2048 bytes, sha256 after the record sector ' + 'a' * 64),
            ('root', '[storage] root record: installed by boot wrong-install, 1024 bytes, sha256 ' + 'a' * 64),
        ]:
            d.args.disk = action
            d.delivery = {'root': {'diskWrite': {'bytes': 1024, 'sha256AfterRecord': 'a' * 64}},
                          'diskRoot': {'installedBy': 'correct-install', 'bytes': 1024, 'sha256AfterRecord': 'a' * 64}}
            d.final_marker = (line.split(':')[0], 'contains')
            self.finish(lambda: d.on_line(line), m.EXIT_SHORT)
            self.assertFalse(d.completion_reported)

    def test_storage_boots_wait_only_for_what_their_shape_can_produce(self):
        root = TOOLS.parents[1]
        metal = json.loads((root / 'docs/metal/boot-path.json').read_text())
        catalog = json.loads((root / 'tools/breenix-runs/Sources/BreenixRuns/Resources/boot-stages-x86_64.json').read_text())
        markers = lambda groups: {marker for group in groups for marker, _ in group}
        install = boot.measured_stages(metal, 'probe', catalog, 'install')
        disk_root = boot.measured_stages(metal, 'probe', catalog, 'disk-root')
        self.assertIn('[storage] read back identical: ', markers(install))
        self.assertIn('[block] ramdisk ', markers(install))
        self.assertNotIn('[fs] root mounted from the installed disk', markers(install))
        self.assertIn('[fs] root mounted from the installed disk', markers(disk_root))
        self.assertNotIn('[block] ramdisk ', markers(disk_root))
        self.assertNotIn('[storage] wrote ', markers(disk_root))
        self.assertIn('[ahci] first sectors read by MSI: ', markers(install) & markers(disk_root))
        self.assertEqual(boot.final_marker(metal, 'probe', catalog, 'install'),
                         ('[storage] read back identical: ', 'contains'))
        self.assertEqual(boot.final_marker(metal, 'probe', catalog, 'disk-root'),
                         ('PROBE dir OK', 'contains'))
        self.assertEqual(boot.final_marker(metal, 'default', catalog, 'ramdisk'),
                         ('[bwm] terminal prompt read back:', 'contains'))

    def test_mode_completion_waits_for_delayed_kernel_producers(self):
        d = self.driver
        d.final_marker = ('mode done', 'line')
        d.required_stages = [[('cpu started', 'line'), ('timer measured', 'line')]]
        d.on_line('mode done')
        d.on_line('timer measured')  # out of order cannot count
        d.on_line('cpu started')
        self.assertEqual(d.required_stages, [[('timer measured', 'line')]])
        self.finish(lambda: d.on_line('timer measured'), m.EXIT_DONE)

    def test_probe_waits_for_done_and_kernel_stages_and_refuses_failed_report(self):
        d = self.driver
        d.args.mode = 'probe'
        definition = d.dir / 'definition/docs/metal'
        definition.mkdir(parents=True)
        m.write_json(definition / 'boot-path.json', {
            'gateArch': 'x86_64', 'fatal': [], 'milestones': [
                {'id': 'network', 'kernel': True, 'stages': {'x86_64': [{'marker': 'DNS answer'}]}},
                {'id': 'fetch', 'stages': {'probe': [{'marker': 'PROBE metal-fetch OK'}]}}
            ]})
        d.load_definition()
        self.assertEqual(d.final_marker, ('PROBE DONE ', 'contains'))
        d.on_line('PROBE metal-fetch OK')
        d.on_line('PROBE DONE passed=17 failed=0')
        self.assertFalse(d.completion_reported)
        self.finish(lambda: d.on_line('DNS answer'), m.EXIT_DONE)
        d.completion_reported = False
        self.finish(lambda: d.on_line('PROBE DONE passed=16 failed=1'), m.EXIT_SHORT)

    def test_panic_oracle_waits_for_its_capture_and_device_records(self):
        d = self.driver
        d.args.mode, d.args.gt710_category = 'probe', 'panic'
        definition = d.dir / 'definition/docs/metal'
        definition.mkdir(parents=True)
        m.write_json(definition / 'boot-path.json', {
            'gateArch': 'x86_64', 'fatal': ['KERNEL PANIC'], 'milestones': []})
        d.load_definition()
        d.on_line('PROBE DONE passed=17 failed=0')
        self.assertFalse(d.final_seen)
        self.assertFalse(d.completion_reported)
        d.kernel_started = 110
        d.on_line('KERNEL PANIC: capture_panic_oracle: deliberate panic', observed_at=120)
        d.on_line('[BXCAP:BEGIN seq=1 edge=PANIC]')
        d.on_line('[BXCAP:END seq=1 edge=PANIC verdict=complete truncated=0 sections_skipped=0]')
        d.on_line('[GPU_PANIC_SCREEN shown=1 observed=1 pixels=1310720 mismatches=0]')
        self.assertFalse(d.completion_reported)
        # Keep the fatal-capture lifecycle used by the companion joiner (exit 1).
        self.finish(lambda: d.on_line('[GPU_PANIC_NATIVE target=42 bound=42 poisons=55,aa equal=1 firmware_writes=0]'), m.EXIT_SHORT)
        self.assertTrue(d.final_seen)
        self.assertEqual(d.fatal_at, 120)
        self.assertTrue(d.completion_reported)

    def test_suite_root_mount_failure_ends_the_attempt_immediately(self):
        d = self.driver
        d.args.mode, d.args.suite = 'suite', 'filesystem'
        d.kernel_started = 120
        for source in ('docs/metal/boot-path.json',
                       'tools/breenix-runs/Sources/BreenixRuns/Resources/boot-stages-x86_64.json'):
            target = d.dir / 'definition' / source
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(TOOLS.parents[1] / source, target)
        d.load_definition()
        d.on_line('[ROOT_MOUNT_FAILURE stage=breenfs-recovery block=1048573]', observed_at=121)
        self.assertIsNone(d.fatal_at)
        marker = 'BREENIX_ROOT_MOUNT_FATAL errno=5'
        self.assertTrue(any(p.search(marker) for p in d.fatal_patterns))
        self.finish(lambda: d.on_line(marker, observed_at=121), m.EXIT_SHORT)
        self.assertEqual(d.fatal_at, 121)

    def test_one_suite_ends_at_its_ready_after_the_memory_record(self):
        d = self.driver
        d.args.mode, d.args.suite = 'suite', 'processes'
        definition = d.dir / 'definition/docs/metal'
        definition.mkdir(parents=True)
        m.write_json(definition / 'boot-path.json', {'gateArch': 'x86_64', 'fatal': [], 'milestones': []})
        d.load_definition()
        d.on_line('SUITE processes DONE passed=154 failed=0 skipped=0 total=154')
        d.on_line('SUITE processes MEMORY reclaimed=PASS free_before=9 free_after=9 allowance=64')
        self.assertFalse(d.completion_reported)
        self.finish(lambda: d.on_line('SUITE_SEQUENCE READY processes'), m.EXIT_DONE)

    def test_suite_answers_each_host_key_record_once_with_boot_reports_on_the_serial_console(self):
        d = self.driver
        d.args.mode, d.args.suite = 'suite', 'console'
        d.console_send = Mock()
        d.wait_replay_ack = Mock(return_value=True)
        record = 'SUITE console HOSTKEY keys/alt-fn seq=4 keys=alt-f2,a'
        with patch.object(boot.hostkeys.time, 'sleep'):
            d.on_line(record)  # before the kernel starts: not a case's record
            self.assertFalse(d.console_send.called)
            d.kernel_started = 120
            d.on_line(record)
            d.on_line(record)  # a serial replay of the same record is answered once
            d.on_line('SUITE console HOSTKEY keys/alt-fn seq=5 keys=alt-f2')
        self.assertEqual([c.args[0] for c in d.console_send.call_args_list], [
            'BXKEY @0000000000000001:4129063a 0400000000000000,04003b0000000000,0400000000000000,0000000000000000',
            'BXKEY @0000000000000002:070f28f9 0000040000000000,0000000000000000',
            'BXKEY @0000000000000003:3052f883 0400000000000000,04003b0000000000,0400000000000000,0000000000000000'])
        self.assertEqual([c.args for c in d.wait_replay_ack.call_args_list], [(1,), (2,), (3,)])
        logged = [c.kwargs['message'] for c in d.event.call_args_list if c.args[0] == 'hostkeys']
        self.assertEqual(len(logged), 2)
        self.assertIn('seq=4 keys=alt-f2,a sent via replay', logged[0])
        # A console boot types no host keys.
        d.args.mode, d.hostkey_watcher = 'console', None
        d.console_send.reset_mock()
        d.on_line('SUITE console HOSTKEY keys/alt-fn seq=6 keys=alt-f2')
        self.assertFalse(d.console_send.called)

    def test_host_text_transport_fits_the_existing_two_second_case_wait(self):
        d = self.driver
        d.args.mode, d.args.suite = 'suite', 'window-manager'
        elapsed = [0.0]
        chunks = []
        def run(command, **kwargs):
            # Retained 080812Z spent 2.5 seconds sending this request. Model
            # four milliseconds per tmux process, in addition to pacing.
            elapsed[0] += 0.004
            if 'input' in kwargs:
                chunks.append(kwargs['input'])
        def sleep(seconds):
            elapsed[0] += seconds
        d.wait_replay_ack = Mock(return_value=True)
        d.hostkey_watcher = boot.hostkeys.Watcher(
            boot.hostkeys.ReplayKeys(d.replay_send, pace=sleep), 'replay', lambda _: None)
        d.kernel_started = 120
        with patch.object(boot.subprocess, 'run', side_effect=run), patch.object(boot.time, 'sleep', side_effect=sleep):
            d.on_line('SUITE window-manager HOSTKEY focus/text-exact seq=398 keys=shift-h,e,l,l,o,space,shift-w,o,r,l,d')
        self.assertEqual(len(d.wait_replay_ack.call_args_list), 11)
        self.assertTrue(chunks)
        self.assertTrue(all(len(chunk) <= 8 for chunk in chunks))
        self.assertLess(elapsed[0], 2.0)

    def test_failed_probe_keeps_failure_and_waits_for_kernel_producers(self):
        d = self.driver
        d.args.mode = 'probe'
        d.final_marker = ('PROBE DONE ', 'contains')
        d.required_stages = [[('DNS answer', 'line')]]
        d.on_line('PROBE DONE passed=16 failed=1')
        self.assertFalse(d.completion_reported)
        self.finish(lambda: d.on_line('DNS answer'), m.EXIT_SHORT)

    def test_final_marker_cannot_override_a_fatal(self):
        d = self.driver
        d.final_marker = ('done', 'line')
        d.fatal_patterns = [re.compile('fatal')]
        d.kernel_started = 120
        d.on_line('fatal')
        d.on_line('done')
        with patch.object(m, 'now', return_value=d.fatal_at + boot.FATAL_GRACE_SECONDS):
            self.finish(d.check_deadlines, m.EXIT_SHORT)

    def test_suite_scoring_is_bounded_and_has_no_management_environment(self):
        d = self.driver
        d.args.mode, d.args.suite = 'suite', 'smoke'
        definition = d.dir / 'definition'
        for name in ('scripts/suite-verdict.py', 'docs/boot-path.json', 'docs/suites/smoke.json',
                     'libs/libbreenix/src/suite_memory.rs'):
            path = definition / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text('fixture')
        (d.dir / 'serial.txt').write_text('fixture')
        def scorer(command, **options):
            self.assertEqual(options['timeout'], boot.SUITE_VERDICT_SECONDS + 5)
            self.assertEqual(options['env'], {'PATH': os.defpath, 'LANG': 'C.UTF-8'})
            self.assertIn('--property=DynamicUser=yes', command)
            self.assertIn('--property=PrivateNetwork=yes', command)
            self.assertIn('--property=RestrictAddressFamilies=AF_UNIX', command)
            self.assertTrue(any(arg.startswith('--property=BindReadOnlyPaths=') for arg in command))
            self.assertIn('--property=RuntimeMaxSec=' + str(boot.SUITE_VERDICT_SECONDS), command)
            self.assertIn('--property=InaccessiblePaths=/etc/breenix-metal /var/lib/breenix-metal /run/breenix-metal', command)
            raise subprocess.TimeoutExpired(command, options['timeout'])
        with patch.object(boot.subprocess, 'run', side_effect=scorer):
            self.assertFalse(d.score_suite())
        self.assertIn('timed out', (d.dir / 'suite-verdict.txt').read_text())

    def test_clock_startup_failure_precedes_suite_case_failures(self):
        d = self.driver
        d.args.mode, d.args.suite = 'suite', 'console'
        definition = d.dir / 'definition'
        for name in ('scripts/suite-verdict.py', 'docs/boot-path.json', 'docs/suites/console.json',
                     'libs/libbreenix/src/suite_memory.rs'):
            path = definition / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text('fixture')
        fixture = TOOLS.parents[1] / 'tests/fixtures/metal-clock-verdict/failed.txt'
        failed = fixture.read_text()
        good = 'GT710_CLOCK_STARTUP full=true gpc_khz=1306451 status=ok\nSUITE console DONE passed=88 failed=0 skipped=0 total=88\n'
        post = 'GT710_CLOCK_STARTUP full=false status=post-option\n' + good.split('\n', 1)[1]
        variants = [
            (failed, 1, 'FAIL: GT 710 clock startup failed: counter/PTIMER bracket exceeds 1 percent'),
            (post, 0, 'FAIL: GT 710 clock startup kept POST (gt710.clocks=post)'),
            (good, 0, 'PASS: console 88/88'),
            ('GT710_CLOCK_FALLBACK stage=Verify reason=bad clock\n' + good, 0, 'FAIL: GT 710 clock startup failed: bad clock'),
            ('GT710_CLOCK_GUARD trip_c=85\n' + good, 0, 'FAIL: GT 710 clock startup failed: GT710_CLOCK_GUARD trip_c=85'),
            ('GT710_CLOCK_CRITICAL temperature_c=95\n' + good, 0, 'FAIL: GT 710 clock startup failed: GT710_CLOCK_CRITICAL temperature_c=95'),
        ]
        for serial, status, expected in variants:
            with self.subTest(expected=expected):
                (d.dir / 'serial.txt').write_text(serial)
                output = 'FAIL: console case ENODEV\n' if status else 'PASS: console 88/88\n'
                result = SimpleNamespace(returncode=status, stdout=output, stderr='')
                with patch.object(boot.subprocess, 'run', return_value=result):
                    self.assertEqual(d.score_suite(), expected.startswith('PASS:'))
                self.assertTrue((d.dir / 'suite-verdict.txt').read_text().startswith(expected))

    def test_milestone_scoring_receives_the_boot_commits_path(self):
        d = self.driver
        d.args.mode, d.args.suite, d.args.milestone = 'suite', 'fixture', 'fixture/first'
        repo = TOOLS.parents[1]
        definition = d.dir / 'definition'
        for source, target in ((repo / 'scripts/suite-verdict.py', 'scripts/suite-verdict.py'),
                               (repo / 'docs/boot-path.json', 'docs/boot-path.json'),
                               (repo / 'libs/libbreenix/src/suite_memory.rs', 'libs/libbreenix/src/suite_memory.rs'),
                               (repo / 'tests/fixtures/suite-verdict/manifest.json', 'docs/suites/fixture.json')):
            path = definition / target
            path.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source, path)
        path = definition / 'docs/efforts/path.json'
        path.parent.mkdir(parents=True)
        path.write_text(json.dumps(dict(efforts=[dict(id='fixture', milestones=[
            dict(id='first', measure=dict(suite='fixture', categories=['first']))])])))
        shutil.copyfile(repo / 'tests/fixtures/suite-verdict/all-pass.txt', d.dir / 'serial.txt')
        real_run = subprocess.run
        def scorer(command, **options):
            binding = next(arg.split('=', 2)[2] for arg in command if arg.startswith('--property=BindReadOnlyPaths='))
            root, sandbox = binding.split(':')
            start = command.index(sys.executable)
            args = [arg.replace(sandbox, root) for arg in command[start:]]
            self.assertEqual(args[-2:], ['--milestone', 'fixture/first'])
            return real_run(args, **options)
        with patch.object(boot.subprocess, 'run', side_effect=scorer):
            self.assertTrue(d.score_suite())
        self.assertIn('milestone categories=first passed=2 total=2', (d.dir / 'suite-verdict.txt').read_text())

    def test_suite_sandbox_scores_retained_breengel_capture_and_refuses_64(self):
        # G35a(2): suite and clock records extracted unchanged from this retained boot.
        d = self.driver
        d.args.mode, d.args.suite = 'suite', 'breengel'
        repo = TOOLS.parents[1]
        definition = d.dir / 'definition'
        source_name = 'libs/libbreenix/src/suite_memory.rs'
        for name in ('scripts/suite-verdict.py', 'docs/boot-path.json',
                     'docs/suites/breengel.json', source_name):
            target = definition / name
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(repo / name, target)
        source = definition / source_name
        source.write_text(source.read_text() + '\n// Retained definition fixture.\n')
        captured = (repo / 'tests/fixtures/metal-suite-verdict/serials/20261105T043719Z-metal.txt').read_text()
        real_run = subprocess.run

        def scorer(command, **options):
            binding = next(arg.split('=', 2)[2] for arg in command
                           if arg.startswith('--property=BindReadOnlyPaths='))
            root, sandbox = binding.split(':')
            start = command.index(sys.executable)
            args = [arg.replace(sandbox, root) for arg in command[start:]]
            result = real_run(args, **options)
            staged_source = Path(root) / source_name
            if staged_source.exists():
                self.assertEqual(staged_source.read_bytes(), source.read_bytes())
            return result

        for allowance, expected in ((48, True), (64, False)):
            with self.subTest(allowance=allowance):
                (d.dir / 'serial.txt').write_text(captured.replace('allowance=48', f'allowance={allowance}'))
                with patch.object(boot.subprocess, 'run', side_effect=scorer):
                    self.assertEqual(d.score_suite(), expected,
                                     (d.dir / 'suite-verdict.txt').read_text())
                verdict = (d.dir / 'suite-verdict.txt').read_text()
                if expected:
                    self.assertIn('PASS: SUITE breengel DONE passed=401 failed=0 skipped=0 total=401', verdict)
                else:
                    self.assertIn('memory allowance 64 differs from MEMORY_RECLAIM_ALLOWANCE_PAGES=48', verdict)

        source.unlink()
        with patch.object(boot.subprocess, 'run', return_value=SimpleNamespace(
                returncode=1, stdout='FAIL: missing source\n', stderr='')) as run:
            with self.assertRaises(FileNotFoundError):
                d.score_suite()
        run.assert_not_called()

    def test_suite_scoring_only_runs_after_confirmed_power_off(self):
        d = self.driver
        d.args.mode, d.args.suite = 'suite', 'smoke'
        for confirmed, expected in [(True, m.EXIT_DONE), (False, m.EXIT_INCOMPLETE)]:
            order = []
            def off(hung):
                order.append('off')
                return confirmed
            def score():
                self.assertEqual(order, ['off'])
                order.append('score')
                return True
            with patch.object(d, 'create_record'), patch.object(d, 'claim'), \
                 patch.object(d, 'prepare_payload'), patch.object(d, 'preflight'), \
                 patch.object(d, 'do_stage'), patch.object(d, 'start_console'), \
                 patch.object(d, 'power_on'), patch.object(d, 'pump_serial'), \
                 patch.object(d, 'watch', side_effect=boot.Finish(m.EXIT_DONE, 'done')), \
                 patch.object(d, 'power_off', side_effect=off), \
                 patch.object(d, 'score_suite', side_effect=score), patch.object(d, 'cleanup'):
                self.assertEqual(d.run(), expected)
            self.assertEqual(order, ['off', 'score'] if confirmed else ['off'])

    def test_scorer_launch_failure_still_releases_the_boot(self):
        d = self.driver
        d.args.mode, d.args.suite = 'suite', 'smoke'
        with patch.object(d, 'create_record'), patch.object(d, 'claim'), \
             patch.object(d, 'prepare_payload'), patch.object(d, 'preflight'), \
             patch.object(d, 'do_stage'), patch.object(d, 'start_console'), \
             patch.object(d, 'power_on'), patch.object(d, 'pump_serial'), \
             patch.object(d, 'watch', side_effect=boot.Finish(m.EXIT_DONE, 'done')), \
             patch.object(d, 'power_off', return_value=True), \
             patch.object(d, 'score_suite', side_effect=OSError('fixture')), \
             patch.object(d, 'cleanup') as cleanup:
            self.assertEqual(d.run(), m.EXIT_SHORT)
        cleanup.assert_called_once_with(m.EXIT_SHORT, keep_lease=False)

    def test_cancelled_sequence_keeps_cancellation_without_a_readback_boot(self):
        d = self.driver
        d.args.mode, d.args.suite = 'suite', 'smoke,files-io'
        d.kernel_started = 110
        with patch.object(d, 'create_record'), patch.object(d, 'claim'), \
             patch.object(d, 'prepare_payload'), patch.object(d, 'preflight'), \
             patch.object(d, 'do_stage'), patch.object(d, 'start_console'), \
             patch.object(d, 'power_on'), patch.object(d, 'pump_serial'), \
             patch.object(d, 'watch', side_effect=boot.Finish(m.EXIT_STOPPED, 'operator stop')), \
             patch.object(d, 'power_off', return_value=True), \
             patch.object(d, 'score_suite') as score, \
             patch.object(d, 'continue_disk_readback') as readback, patch.object(d, 'cleanup'):
            self.assertEqual(d.run(), m.EXIT_STOPPED)
        score.assert_not_called()
        readback.assert_not_called()

    def test_linux_completion_requires_checked_census(self):
        import metal_census
        from metal_census_test import capture
        d = self.driver
        d.census = metal_census.Census()
        lines, _ = capture()
        for line in lines[:-1]:
            d.on_line(line)
        self.assertIsNotNone(d.kernel_started)
        self.finish(lambda: d.on_line(lines[-1]), m.EXIT_DONE)
        d.census = metal_census.Census()
        d.on_line('metal-linux-start')
        self.finish(lambda: d.on_line('metal-linux-ok'), m.EXIT_SHORT)

    def test_linux_evidence_write_failure_still_closes_record(self):
        d = self.driver
        d.census = Mock()
        d.census.write.side_effect = OSError('fixture storage failure')
        with patch.object(d, 'create_record'), patch.object(d, 'claim'), \
             patch.object(d, 'prepare_payload'), patch.object(d, 'preflight'), \
             patch.object(d, 'do_stage'), patch.object(d, 'start_console'), \
             patch.object(d, 'power_on'), patch.object(d, 'watch', side_effect=boot.Finish(m.EXIT_DONE, 'done')), \
             patch.object(d, 'power_off', return_value=True) as off, patch.object(d, 'cleanup') as cleanup:
            self.assertEqual(d.run(), m.EXIT_INCOMPLETE)
        off.assert_called_once_with(False)
        cleanup.assert_called_once_with(m.EXIT_INCOMPLETE, keep_lease=False)

    def test_linux_payload_rejects_tampered_efi_before_staging(self):
        d = self.driver
        d.args.payload = 'linux'
        inputs = d.stage / 'inputs'
        inputs.mkdir(parents=True)
        (inputs / 'ready').touch()
        (inputs / 'metal-linux.efi').write_bytes(b'changed')
        m.write_json(inputs / 'build.json', {'files': {'efi': {'size': 7, 'sha256': 'bad'}}})
        self.finish(d.prepare_payload, m.EXIT_CANCELLED)
        self.assertIsNone(d.payload_facts)

    def test_linux_payload_checks_config_and_retains_manifest(self):
        d = self.driver
        d.args.payload = 'linux'
        inputs = d.stage / 'inputs'
        inputs.mkdir(parents=True)
        (inputs / 'ready').touch()
        import metal_census
        image = b'MZfixture'
        config = ('\n'.join('CONFIG_' + name + '=y' for name in metal_census.REQUIRED_CONFIG) +
                  '\nCONFIG_INITRAMFS_SOURCE="fixture"\n').encode()
        (inputs / 'metal-linux.efi').write_bytes(image)
        (inputs / 'config').write_bytes(config)
        manifest = {'files': {'efi': {'size': len(image), 'sha256': hashlib.sha256(image).hexdigest()},
                              'config': {'size': len(config), 'sha256': 'bad'}}}
        m.write_json(inputs / 'build.json', manifest)
        self.finish(d.prepare_payload, m.EXIT_CANCELLED)
        manifest['files']['config']['sha256'] = hashlib.sha256(config).hexdigest()
        m.write_json(inputs / 'build.json', manifest)
        d.prepare_payload()
        self.assertEqual(d.payload_facts['contentType'], 'application/efi')
        self.assertEqual((d.dir / 'linux-config').read_bytes(), config)
        self.assertEqual(m.read_json(d.dir / 'linux-build.json'), manifest)

    def test_deadlines_require_the_actual_phase_evidence(self):
        d = self.driver
        d.post_budget = 20
        with patch.object(m, 'now', return_value=121):
            self.finish(d.check_deadlines, m.EXIT_HUNG)
            d.request_at = 110
            d.check_deadlines()
        with patch.object(m, 'now', return_value=171):
            self.finish(d.check_deadlines, m.EXIT_DELIVERY)
        d.first_byte_at = 111
        d.last_progress = 112
        with patch.object(m, 'now', return_value=128):
            self.finish(d.check_deadlines, m.EXIT_DELIVERY)
        d.last_progress = 171
        with patch.object(m, 'now', return_value=172):
            self.finish(d.check_deadlines, m.EXIT_DELIVERY)
        d.complete_at = 120
        with patch.object(m, 'now', return_value=181):
            self.finish(d.check_deadlines, m.EXIT_DELIVERY)
        d.seen.add('bootloader')
        with patch.object(m, 'now', return_value=241):
            self.assertTrue(self.finish(d.check_deadlines, m.EXIT_HUNG).hung)
        d.kernel_started = 125
        d.last_serial = 425
        with patch.object(m, 'now', return_value=426):
            self.finish(d.check_deadlines, m.EXIT_SHORT)
        d.lease_ceiling = 400
        with patch.object(m, 'now', return_value=426):
            self.finish(d.check_deadlines, m.EXIT_HUNG)

    def test_suite_deadline_and_attempt_ceiling_stop_unfinished_boots(self):
        d = self.driver
        d.args.mode = 'suite'
        d.request_at = d.complete_at = d.kernel_started = 110
        d.last_serial = 530
        with patch.object(m, 'now', return_value=530):
            d.check_deadlines()
        with patch.object(m, 'now', return_value=531):
            self.finish(d.check_deadlines, m.EXIT_SHORT)
        d.lease_ceiling = d.t0 + boot.ceiling_seconds(d.args)
        d.kernel_started = d.last_serial = 1419
        with patch.object(m, 'now', return_value=1419):
            d.check_deadlines()
        with patch.object(m, 'now', return_value=1420):
            self.assertTrue(self.finish(d.check_deadlines, m.EXIT_HUNG).hung)

    def test_persistent_export_allows_both_images_with_progress_and_stops_on_silence(self):
        d = self.driver
        d.args.payload = 'persistent-export'
        d.lease_ceiling = d.t0 + boot.ceiling_seconds(d.args)
        d.request_at = d.t0 + 100
        d.complete_at = d.export_started = d.t0 + 300
        # The 8 GiB system and 16 GiB home images take 12,288 seconds at 2 MiB/s.
        d.last_serial = d.export_started + 12_288
        with patch.object(m, 'now', return_value=d.last_serial):
            d.check_deadlines()
        with patch.object(m, 'now', return_value=d.last_serial + 121):
            stalled = self.finish(d.check_deadlines, m.EXIT_HUNG)
            self.assertEqual(str(stalled), 'persistent export stopped reporting progress')
        d.last_serial = d.lease_ceiling
        with patch.object(m, 'now', return_value=d.lease_ceiling):
            timed_out = self.finish(d.check_deadlines, m.EXIT_HUNG)
            self.assertEqual(str(timed_out), 'the attempt ceiling passed')

    def test_window_manager_deadlines_and_attempt_ceilings(self):
        d = self.driver
        d.args.mode = 'suite'
        for name, deadline in [('console', 420), ('gpu', 420), ('breengel', 900), ('processes', 420)]:
            d.args.suite = name
            self.assertEqual(boot.mode_deadline_seconds(d.args), deadline)
            self.assertEqual(boot.ceiling_seconds(d.args), 1320)
        for sequence, ceiling in [('window-manager', 2220), ('window-manager,console', 2640),
                                  ('console,window-manager', 3120), ('breengel,gpu', 1740),
                                  ('console,breengel', 2220), ('gpu,console', 1740)]:
            d.args.suite = sequence
            self.assertEqual(boot.ceiling_seconds(d.args), ceiling)
        d.args.suite = 'window-manager'
        self.assertEqual(boot.mode_deadline_seconds(d.args), 1800)
        self.assertGreater(boot.ceiling_seconds(d.args), 1800)
        d.on_line(f'SUITE window-manager START cases={WM_CASES}', observed_at=130)
        self.assertEqual(d.suite_started, 130)
        d.args.mode = 'default'
        self.assertEqual(boot.mode_deadline_seconds(d.args), 300)
        self.assertEqual(boot.ceiling_seconds(d.args), 900)

    def test_busybox_sizing_and_sequence_deadlines(self):
        args = self.driver.args
        args.mode = 'suite'
        args.milestone = 'toolchain/busybox-on-box'
        args.suite = 'toolchain'
        self.assertEqual(boot.mode_deadline_seconds(args), 1969)
        self.assertGreaterEqual(boot.ceiling_seconds(args), 1969 + 420)
        args.suite = 'toolchain,libc,utilities'
        self.assertEqual([boot.mode_deadline_seconds(args, name) for name in args.suite.split(',')],
                         [1969, 3250, 2425])
        self.assertGreaterEqual(boot.ceiling_seconds(args), 7644 + 420)
        args.milestone = 'toolchain/c17-libc-suite'
        self.assertEqual(boot.mode_deadline_seconds(args), 420)

    def test_llvm_deadline_covers_case_allowances_plus_a_quarter(self):
        root = TOOLS.parents[1]
        runner = (root / 'libs/libbreenix/src/suite.rs').read_text()
        table = runner.split('pub const NAMED_CASE_ALLOWANCES:', 1)[1].split(';', 1)[0]
        allowances = [int(limit.replace('_', '')) for limit in
                      re.findall(r'\(\s*"llvm"\s*,\s*"[^"]+"\s*,\s*([\d_]+)\s*,?\s*\)', table)]
        self.assertEqual(len(allowances), 6)
        args = self.driver.args
        args.mode = 'suite'
        args.suite = 'llvm'
        # The sized allowances fit the ordinary suite deadline, as other suites do.
        self.assertEqual(boot.mode_deadline_seconds(args), 420)
        self.assertGreaterEqual(boot.mode_deadline_seconds(args) * 1000 * 4, sum(allowances) * 5)

    def test_busybox_sequence_gate_covers_registered_case_allowances(self):
        root = TOOLS.parents[1]
        runner = (root / 'libs/libbreenix/src/suite.rs').read_text()
        default = int(re.search(r'DEFAULT_CASE_LIMIT_MS: u64 = ([\d_]+);', runner)[1])
        table = runner.split('pub const NAMED_CASE_ALLOWANCES', 1)[1].split('];', 1)[0]
        named = {(suite, case): int(ms) for suite, case, ms in
                 re.findall(r'\("([^"]+)", "([^"]+)", ([\d_]+)\)', table)}
        # Ruling 68 bounds configure and inventory from serial timestamps and
        # reserves two thirds of the observed applet-group time for each half.
        # Source: boot 20261123T234655Z-metal. Serial seconds: configure started
        # (oldconfig) at 1795478939 and inventory at 1795478958, so the 20 s and
        # 13 s figures are bounds with 1 s resolution; build-applets-3 objects
        # 65-94 took 34.280 s. Each 50 s applet-half allowance exceeds the whole
        # 34.28 s group, so either half fits even if the split is uneven.
        busybox_ms = {
            'unpack': 6941, 'patch': 4908, 'generators': 22189,
            'configure': 20000, 'inventory': 13000,
            'build-libbb-1': 22734, 'build-libbb-2': 20269,
            'build-libbb-3': 22132, 'build-libbb-4': 29606,
            'build-applets-1': 23997, 'build-applets-2': 23476,
            'build-applets-3': 22854, 'build-applets-4': 22854,
            'link-and-list': 5963, 'required-usage': 83,
        }
        self.assertEqual(
            {case: ms for (suite, case), ms in named.items()
             if suite == 'toolchain' and case.startswith('busybox/')},
            {f'busybox/{case}': min(60000, ((2 * ms + 9999) // 10000) * 10000)
             for case, ms in busybox_ms.items()},
        )
        args = self.driver.args
        args.mode = 'suite'
        args.milestone = 'toolchain/busybox-on-box'
        args.suite = 'toolchain,libc,utilities'
        sequence_ms = 0
        for suite in boot.suites(args):
            manifest = json.loads((root / f'docs/suites/{suite}.json').read_text())
            cases = {f'{category["id"]}/{case["id"]}' for category in manifest['categories']
                     for case in category['cases']}
            suite_ms = sum(named.get((suite, case), default) for case in cases)
            self.assertTrue({case for name, case in named if name == suite} <= cases)
            sequence_ms += suite_ms
            minimum_s = (suite_ms * 5 + 3999) // 4000
            self.assertGreaterEqual(boot.mode_deadline_seconds(args, suite), minimum_s, suite)
        self.assertGreaterEqual(boot.ceiling_seconds(args), (sequence_ms * 5 + 3999) // 4000)

    def test_shared_case_allowance_guard_rejects_edits(self):
        runner = TOOLS.parents[1] / 'libs/libbreenix/src/suite.rs'
        read_text = Path.read_text
        original = read_text(runner)
        patch_case = '("toolchain", "busybox/patch", 10_000),'
        for replacement in (
            patch_case.replace('10_000', '60_000'),
            patch_case + '\n    ("time", "clocks/realtime", 20_000),',
        ):
            with self.subTest(replacement=replacement):
                start = original.index('pub const NAMED_CASE_ALLOWANCES')
                changed = original[:start] + original[start:].replace(patch_case, replacement, 1)
                self.assertNotEqual(original, changed)

                def read_with_edit(path, *args, **kwargs):
                    return changed if path == runner else read_text(path, *args, **kwargs)

                with patch.object(Path, 'read_text', new=read_with_edit):
                    with self.assertRaisesRegex(AssertionError, 'shared case allowance table changed'):
                        self.test_arm_busybox_allowances_match_acceptance()

    def test_arm_busybox_allowances_match_acceptance(self):
        root = TOOLS.parents[1]
        runner = (root / 'libs/libbreenix/src/suite.rs').read_text()
        shared = runner.split('pub const NAMED_CASE_ALLOWANCES', 1)[1].split('];', 1)[0]
        self.assertEqual(hashlib.sha256(shared.encode()).hexdigest(),
                         'ac32db39150413344c0f56941aabf601ce11409c2433cb0eaa916747c992030f',
                         'shared case allowance table changed')
        table = runner.split('pub const ARM_BUSYBOX_CASE_ALLOWANCES', 1)[1].split('];', 1)[0]
        entries = re.findall(r'\("([^"]+)", "([^"]+)", ([\d_]+)\)', table)
        manifest = json.loads((root / 'docs/suites/toolchain.json').read_text())
        cases = {f'{category["id"]}/{case["id"]}' for category in manifest['categories']
                 if category['id'] == 'busybox' for case in category['cases']}
        self.assertEqual(len(cases), 15)
        self.assertEqual(len(entries), 15)
        # ARM64 QEMU 20261124T035533Z-qemu-55077. The regrouped
        # build cases use per-goal averages from the observed group times.
        measured_limits = {
            'unpack': 10_000, 'patch': 10_000, 'generators': 40_000,
            'configure': 40_000, 'inventory': 20_000,
            'build-libbb-1': 60_000, 'build-libbb-2': 60_000,
            'build-libbb-3': 60_000, 'build-libbb-4': 60_000,
            'build-applets-1': 60_000, 'build-applets-2': 60_000,
            'build-applets-3': 50_000, 'build-applets-4': 50_000,
            'link-and-list': 20_000, 'required-usage': 10_000,
        }
        self.assertEqual({f'busybox/{phase}' for phase in measured_limits}, cases)
        self.assertEqual({(suite, case, int(ms.replace('_', ''))) for suite, case, ms in entries},
                         {('toolchain', f'busybox/{phase}', ms) for phase, ms in measured_limits.items()})
        spec = importlib.util.spec_from_file_location('boot_progress', root / 'scripts/boot_progress.py')
        progress = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(progress)
        for _, _, ms in entries:
            limit = int(ms.replace('_', ''))
            self.assertLessEqual(limit, 60_000)
            self.assertLess(limit, progress.STALL_SECONDS * 1000)

    def test_ui_testing_deadline_ceiling_and_start(self):
        d = self.driver
        d.args.mode, d.args.suite = 'suite', 'ui-testing'
        self.assertEqual(boot.mode_deadline_seconds(d.args), 1800)
        self.assertEqual(boot.ceiling_seconds(d.args), 2220)
        d.on_line('SUITE ui-testing START cases=206', observed_at=130)
        self.assertEqual(d.suite_started, 130)
        with patch.object(boot.threading, 'Thread') as thread:
            d.start_hostkey_reader()
            thread.assert_not_called()

    def test_ui_upload_scoped_routes_and_diagnostic_caps(self):
        import gt710_upload as upload
        import io
        class Handler:
            def __init__(self, path):
                self.path, self.rfile, self.connection = path, io.BytesIO(b'x'), self
                self.headers = {'Content-Length': '1', 'X-Content-SHA256': hashlib.sha256(b'x').hexdigest()}
                self.code = None
            def settimeout(self, value): pass
            def shutdown(self, direction): pass
            def send_error(self, code, *args): self.code = code
            def send_response(self, code): self.code = code
            def send_header(self, *args): pass
            def end_headers(self): pass
        with tempfile.TemporaryDirectory() as tmp:
            state = Path(tmp)
            (state / 'boots/sample/native-suites/ui-testing').mkdir(parents=True)
            route = '/gt710-upload/' + 'a' * 64
            with patch.object(upload.m, 'STATE', state), \
                 patch.object(upload.m, 'read_lease', return_value=dict(id='sample', state='powered')):
                for suite, count, label, expected in [('ui-testing', 15, 'uitest-' + 'a' * 16, 200),
                        ('ui-testing', 16, 'uitest-' + 'b' * 16, 404),
                        ('ui-testing', 0, 'test', 404),
                        ('ui-testing', 0, 'uitest-' + 'A' * 16, 404),
                        ('ui-testing', 0, 'uitest-' + 'a' * 15, 404),
                        ('window-manager', 15, 'test', 200), ('window-manager', 16, 'test', 404)]:
                    directory = state / 'boots/sample/native-suites' / suite
                    directory.mkdir(parents=True, exist_ok=True)
                    intent = dict(id='sample', route=route, suite='console,' + suite, suiteSlots={suite: dict(
                        id='sample', route=route + '/suites/' + suite, suite=suite, complete=True,
                        diagnosticUploads={str(n): {} for n in range(count)})})
                    (state / 'gt710-upload.json').write_text(json.dumps(intent))
                    h = Handler(route + '/suites/' + suite + '/diagnostics/' + label)
                    upload.receive(h)
                    self.assertEqual(h.code, expected)
                    (directory / ('diagnostic-' + label + '.bin')).unlink(missing_ok=True)

    def test_ui_diagnostics_share_the_64_mib_boot_bound(self):
        import gt710_upload as upload
        import io
        class Handler:
            def __init__(self, path):
                self.path, self.connection = path, self
                self.rfile = io.BytesIO(b'xy')
                self.headers = {'Content-Length': '2', 'X-Content-SHA256': hashlib.sha256(b'xy').hexdigest()}
                self.code = None
            def settimeout(self, value): pass
            def shutdown(self, direction): pass
            def send_error(self, code, *args): self.code = code
            def send_response(self, code): self.code = code
            def send_header(self, *args): pass
            def end_headers(self): pass
        route = '/gt710-upload/' + 'a' * 64
        for sequence in (False, True):
            for total, expected in ((upload.MAX_TOTAL - 2, 200), (upload.MAX_TOTAL - 1, 400)):
                with self.subTest(sequence=sequence, total=total), tempfile.TemporaryDirectory() as tmp:
                    state = Path(tmp)
                    slot = dict(id='sample', suite='ui-testing', route=route, complete=True,
                                bytes=1, pictureBytes=total - 3, diagnosticBytes=1, screenBytes=1)
                    intent = slot
                    if sequence:
                        slot['route'] += '/suites/ui-testing'
                        intent = dict(id='sample', suite='console,ui-testing', route=route,
                                      aggregateBytes=total, suiteSlots={'ui-testing': slot})
                    (state / 'gt710-upload.json').write_text(json.dumps(intent))
                    with patch.object(upload.m, 'STATE', state), \
                         patch.object(upload.m, 'read_lease', return_value=dict(id='sample', state='powered')):
                        h = Handler(slot['route'] + '/diagnostics/uitest-' + 'c' * 16)
                        upload.receive(h)
                    self.assertEqual(h.code, expected)
                    directory = state / 'boots/sample'
                    if sequence: directory /= 'native-suites/ui-testing'
                    payload = directory / ('diagnostic-uitest-' + 'c' * 16 + '.bin')
                    self.assertEqual(payload.exists(), expected == 200)
                    self.assertFalse(Path(str(payload) + '.partial').exists())
                    if expected == 200:
                        stored = json.loads((state / 'gt710-upload.json').read_text())
                        admitted = stored['aggregateBytes'] if sequence else sum(stored.get(k, 0) for k in ('bytes', 'pictureBytes', 'diagnosticBytes', 'screenBytes'))
                        self.assertEqual(admitted, upload.MAX_TOTAL)

    def test_window_manager_starts_the_hostkey_reader(self):
        d = self.driver
        d.args.mode, d.args.suite = 'suite', 'window-manager'
        with patch.object(boot.threading, 'Thread') as thread:
            d.start_hostkey_reader()
            thread.assert_called_once()
            thread.return_value.start.assert_called_once()

    def test_breengel_uses_its_900_second_suite_gate(self):
        d = self.driver
        d.args.mode, d.args.suite = 'suite', 'breengel'
        d.request_at = d.complete_at = d.kernel_started = 110
        d.on_line('SUITE breengel START cases=401', observed_at=130)
        d.last_serial = 1030
        with patch.object(m, 'now', return_value=1030):
            d.check_deadlines()
        with patch.object(m, 'now', return_value=1031):
            self.finish(d.check_deadlines, m.EXIT_SHORT)

    def test_each_suite_of_a_multi_suite_boot_gets_its_own_deadline(self):
        d = self.driver
        d.args.mode, d.args.suite = 'suite', 'directories,processes,time'
        self.assertEqual(boot.ceiling_seconds(d.args), boot.CEILING_SECONDS['suite'] + 2 * boot.MODE_DEADLINE_SECONDS['suite'])
        d.t0 = d.request_at = d.complete_at = d.kernel_started = 110
        d.last_serial = 900
        d.lease_ceiling = 2000
        d.on_line('SUITE processes START cases=154', observed_at=500)
        d.on_line('SUITE processes CASE fork PASS ms=1', observed_at=910)
        self.assertEqual(d.lease_ceiling, 2000)
        with patch.object(m, 'now', return_value=920):
            d.check_deadlines()
        with patch.object(m, 'now', return_value=921):
            self.finish(d.check_deadlines, m.EXIT_SHORT)

    def test_404_and_fatal_capture_graces(self):
        d = self.driver
        d.request_at = d.not_found_at = 110
        with patch.object(m, 'now', return_value=139):
            d.check_deadlines()
        with patch.object(m, 'now', return_value=140):
            self.finish(d.check_deadlines, m.EXIT_DELIVERY)
        d.fatal_at = 130
        with patch.object(m, 'now', return_value=135):
            self.finish(d.check_deadlines, m.EXIT_SHORT)

    def test_http_requires_a_matching_complete_transfer(self):
        d = self.driver
        d.on_http({'event': 'head', 't': 99, 'id': d.id})
        self.assertIsNone(d.request_at)
        d.on_http({'event': '404', 't': 101, 'route': False})
        self.assertIsNone(d.request_at)
        with patch.object(m, 'record_post_time') as record:
            d.on_http({'event': 'head', 't': 110, 'id': d.id})
            record.assert_called_once_with(d.id, 10)
        self.assertIsNone(d.complete_at)
        d.on_http({'event': 'complete', 't': 111, 'id': 'another', 'matches': True})
        self.assertIsNone(d.complete_at)
        d.on_http({'event': 'start', 't': 112, 'id': d.id})
        d.on_http({'event': 'progress', 't': 113, 'id': d.id, 'bytes': 1, 'total': 1})
        self.finish(lambda: d.on_http({'event': 'complete', 't': 114, 'id': d.id, 'matches': False}),
                    m.EXIT_DELIVERY)
        self.assertIsNone(d.complete_at)
        d.on_http({'event': 'complete', 't': 115, 'id': d.id, 'matches': True, 'sha256': 'digest'})
        self.assertEqual(d.complete_at, 115)
        self.assertEqual(d.delivery['transferSeconds'], 3)
        d.kernel_started = 116
        self.finish(lambda: d.on_http({'event': '404', 't': 117, 'route': True}), m.EXIT_SHORT)

    def redactor_for_events(self):
        return m.Redactor(m.load_site(FIXTURES / 'redact-site.env'))

    def test_host_events_keep_source_times_after_delayed_polling(self):
        d = self.driver
        d.event = boot.Driver.event.__get__(d, boot.Driver)
        d.redact = self.redactor_for_events()
        with patch.object(m, 'now', return_value=130), patch.object(m, 'record_post_time'):
            d.on_http({'event': 'start', 't': 110, 'id': d.id})
            d.on_http({'event': 'complete', 't': 111, 'id': d.id, 'matches': True, 'sha256': '3a' * 32})
            d.on_line(boot.HANDOFF_LINE, observed_at=112)
        events = [json.loads(line) for line in (d.dir / 'events.jsonl').read_text().splitlines()]
        stamps = {event['event']: event['t'] for event in events}
        self.assertEqual(stamps['image-request'], 110)
        self.assertEqual(stamps['image-complete'], 111)
        self.assertEqual(stamps['handoff'], 112)
        self.assertEqual(d.kernel_started, 112)
        complete = next(event for event in events if event['event'] == 'image-complete')
        self.assertEqual(complete['seconds'], 11)
        self.assertEqual(complete['sha256'], '3a' * 32)

    def test_power_on_uses_queue_dispatch_time(self):
        d = self.driver
        d.event = boot.Driver.event.__get__(d, boot.Driver)
        self.ready()
        m.claim_lease({'id': d.id, 'pid': os.getpid()}, wait=False)
        with patch.object(m, 'rf', return_value={'startedAt': 105, 'completedAt': 106}), \
             patch.object(m, 'rf_get', return_value={'Boot': {'BootSourceOverrideEnabled': 'Once',
                                                           'BootSourceOverrideTarget': 'UefiHttp'}}), \
             patch.object(m, 'now', return_value=108):
            d.power_on()
        self.assertEqual(d.t0, 105)
        self.assertEqual(m.read_lease()['powerOnAt'], 105)
        events = [json.loads(line) for line in (d.dir / 'events.jsonl').read_text().splitlines()]
        self.assertEqual(next(event['t'] for event in events if event['event'] == 'power-on'), 105)

    def test_reset_detection_uses_serial_and_boot_progress(self):
        d = self.driver
        d.on_line(boot.BOOTLOADER_LINE)
        d.on_line(boot.HANDOFF_LINE)
        self.assertIsNotNone(d.kernel_started)
        self.finish(lambda: d.on_line(boot.BOOTLOADER_LINE), m.EXIT_SHORT)
        for state in boot.RUNNING_STATES:
            d.bmc_events = [{'t': 120, 'progress': {'LastState': state}}]
            d.pump_bmc()
        d.bmc_events = [{'t': 120, 'progress': {'LastState': 'MemoryInit'}}]
        self.finish(d.pump_bmc, m.EXIT_SHORT)

    def test_default_boot_script_alone_does_not_complete_desktop(self):
        root = TOOLS.parents[1]
        definition = json.loads((root / 'docs/metal/boot-path.json').read_text())
        catalog = json.loads((root / 'tools/breenix-runs/Sources/BreenixRuns/Resources/boot-stages-x86_64.json').read_text())
        d = self.driver
        d.final_marker = boot.final_marker(definition, 'default', catalog)
        d.required_stages = boot.measured_stages(definition, 'default', catalog)
        # Feed the other required stages while withholding desktop readiness.
        for group in list(d.required_stages):
            for marker, _ in list(group):
                if marker.startswith('[init] desktop services') or marker.startswith('[bwm]'):
                    continue
                d.on_line(marker.split('|')[0])
        self.assertFalse(d.final_seen)
        self.assertFalse(d.completion_reported)

    def test_default_waits_for_the_unterminated_getty_prompt(self):
        d = self.driver
        d.final_marker = ("Breenix login:", "contains")
        d.required_stages = [[("[init] Boot script completed", "contains"), d.final_marker]]
        raw = d.dir / "serial.raw"
        raw.write_bytes(b"[init] Boot script completed\nBreenix log")
        d.pump_serial()
        self.assertFalse(d.final_seen)
        with raw.open("ab") as stream:
            stream.write(b"in: ")
        self.finish(d.pump_serial, m.EXIT_DONE)
        self.assertFalse(any(d.required_stages))
        self.assertTrue((d.dir / "serial.txt").read_text().endswith("Breenix login: "))

    def test_finish_does_not_discard_the_rest_of_a_serial_read(self):
        d = self.driver
        d.final_marker = ('DONE|FINISHED', 'line')
        (d.dir / 'serial.raw').write_bytes(b'prefix\nDONE\nbacktrace\npartial')
        self.finish(d.pump_serial, m.EXIT_DONE)
        self.assertEqual((d.dir / 'serial.txt').read_text(), 'prefix\nDONE\nbacktrace\npartial')
        self.assertEqual(d.line, 'partial')
        with (d.dir / 'serial.raw').open('ab') as raw:
            raw.write(b' end\n')
        d.pump_serial()
        self.assertEqual(d.line, '')
        self.assertTrue((d.dir / 'serial.txt').read_text().endswith('partial end\n'))

    def test_final_marker_alternatives_and_exact_lines(self):
        self.assertTrue(boot.marker_matches(('DONE|FINISHED', 'line'), 'FINISHED'))
        self.assertFalse(boot.marker_matches(('DONE|FINISHED', 'line'), 'not DONE yet'))
        self.assertTrue(boot.marker_matches(('DONE|FINISHED', 'contains'), 'stage FINISHED'))
        definition = {'milestones': [{'bootShapes': ['ramdisk'], 'stages': {'default': [{'marker': 'DONE|OK', 'match': 'line'}]}}]}
        self.assertEqual(boot.final_marker(definition, 'default', {}), ('DONE|OK', 'line'))

    def test_failed_preflight_power_off_quarantines(self):
        self.ready()
        m.claim_lease({'id': self.driver.id, 'pid': os.getpid()}, wait=False)
        with patch.object(m, 'machine_checks', return_value=([], {'power': 'On'})), \
             patch.object(m, 'force_off_and_wait', return_value=False):
            self.finish(self.driver.preflight, m.EXIT_DELIVERY)
        self.assertEqual(m.read_lease()['state'], 'quarantined')
        self.assertFalse(m.release_lease(self.driver.id))

    def test_uncertain_power_on_keeps_quarantine_after_power_off(self):
        d = self.driver
        self.ready()
        m.claim_lease({'id': d.id, 'pid': os.getpid()}, wait=False)
        def rf(method, *args, **kwargs):
            if method == 'POST':
                self.assertEqual(m.read_lease()['state'], 'powered')
                raise m.BmcError('queue timeout')
            return {}
        with patch.object(m, 'rf', side_effect=rf), \
             patch.object(m, 'rf_get', return_value={'Boot': {'BootSourceOverrideEnabled': 'Once',
                                                           'BootSourceOverrideTarget': 'UefiHttp'}}):
            self.finish(d.power_on, m.EXIT_DELIVERY)
        self.assertIsNotNone(d.t0)
        with patch.object(m, 'force_off_and_wait', return_value=True):
            self.assertTrue(d.power_off(False))
        self.assertEqual(m.read_lease()['state'], 'quarantined')
        self.assertFalse(m.release_lease(d.id))

    def test_nmi_option_sends_the_nmi_before_powering_off_a_finished_kernel(self):
        d = self.driver
        d.kernel_started = 105
        sent = []
        with patch.object(m, 'rf', side_effect=lambda method, path, body, **kw: sent.append(body['ResetType'])), \
             patch.object(m, 'force_off_and_wait', return_value=True), patch.object(boot, 'NMI_CAPTURE_SECONDS', 0):
            self.assertTrue(d.power_off(False))
            self.assertEqual(sent, [], 'a finished boot gets no NMI by default')
            d.args.nmi = True
            self.assertTrue(d.power_off(False))
        self.assertEqual(sent, ['Nmi'])

    def test_queued_boot_can_stop_before_or_after_waiting(self):
        self.ready()
        m.claim_lease({'id': 'other', 'pid': os.getpid()}, wait=False)
        d = self.driver
        d.t0 = None
        def stop(delay):
            (d.dir / 'stop-request').touch()
        with patch.object(m.time, 'sleep', side_effect=stop):
            self.finish(d.claim, m.EXIT_CANCELLED)
        self.assertEqual(m.read_lease()['id'], 'other')
        m.release_lease('other')
        self.finish(d.claim, m.EXIT_CANCELLED)
        self.assertIsNone(m.read_lease())

    def test_preflight_checks_ahci_and_inventory_collection(self):
        site = m.load_site(FIXTURES / 'redact-site.env')
        self.assertEqual(m.expected_bios(site)['EmbSata'], 'AhciMode')
        def get(path):
            if path == m.LC_ATTRIBUTES:
                return {'Attributes': {'LCAttributes.1.CollectSystemInventoryOnRestart': 'Enabled'}}
            if path == m.SYSTEM + '/Bios':
                return {'Attributes': dict(m.expected_bios(site), **m.KEPT_BIOS)}
            if path == m.MANAGER_ATTRIBUTES:
                return {'Attributes': m.EXPECTED_MANAGER}
            return {'PowerState': 'Off', 'Boot': {'BootSourceOverrideEnabled': 'Disabled'}}
        with patch.object(m, 'rf_get', side_effect=get):
            rows, _ = m.machine_checks(site)
        self.assertEqual([row[0] for row in m.failed_checks(rows)],
                         ['lc.LCAttributes.1.CollectSystemInventoryOnRestart'])

    def test_preflight_rejects_usb_and_video_drift(self):
        site = m.load_site(FIXTURES / 'redact-site.env')
        site.update(INTERNAL_USB='Off', USB_MANAGED_PORT='Off')
        expected = m.expected_bios(site)
        self.assertEqual({key: expected[key] for key in
                          ('UsbPorts', 'GenericUsbBoot', 'EmbVideo', 'InternalUsb', 'UsbManagedPort')},
                         {'UsbPorts': 'AllOn', 'GenericUsbBoot': 'Disabled', 'EmbVideo': 'Enabled',
                          'InternalUsb': 'Off', 'UsbManagedPort': 'Off'})
        def get(path):
            if path == m.SYSTEM + '/Bios':
                return {'Attributes': dict(expected, **m.KEPT_BIOS,
                                           UsbPorts='AllOff', GenericUsbBoot='Enabled', EmbVideo='Disabled')}
            if path == m.MANAGER_ATTRIBUTES:
                return {'Attributes': m.EXPECTED_MANAGER}
            if path == m.LC_ATTRIBUTES:
                return {'Attributes': m.EXPECTED_LC}
            return {'Boot': {'BootSourceOverrideEnabled': 'Disabled'}}
        with patch.object(m, 'rf_get', side_effect=get):
            rows, _ = m.machine_checks(site)
        self.assertEqual([name for name, _, _ in m.failed_checks(rows)],
                         ['bios.UsbPorts', 'bios.GenericUsbBoot', 'bios.EmbVideo'])

    def test_sata_off_policy_is_checked_explicitly(self):
        site = m.load_site(FIXTURES / 'redact-site.env')
        site['SATA_MODE'] = 'Off'
        self.assertEqual(m.expected_bios(site)['EmbSata'], 'Off')

    def test_follow_refuses_shell_input_before_remote_execution(self):
        run = load_script('metal-run')
        with patch.object(run, 'in_metal') as remote:
            with self.assertRaises(SystemExit):
                run.follow({}, 'id; touch injected')
            remote.assert_not_called()

    def test_sha_requires_target_ancestry(self):
        run = load_script('metal-run')
        with patch.object(run, 'resolve', return_value='b' * 40), \
             patch.object(run, 'in_build', return_value=SimpleNamespace(returncode=1)) as remote:
            with self.assertRaises(SystemExit):
                run.verify_target({'BUILD_REPO': 'fixture'}, 'a' * 40, 'main')
            self.assertIn('merge-base', remote.call_args.args)


class SetupHelpTest(unittest.TestCase):
    def test_public_help_omits_the_controller_account_procedure(self):
        shown = subprocess.run([sys.executable, str(TOOLS / 'metal-setup'), '--help'],
                               capture_output=True, text=True, check=True).stdout
        self.assertIn('readback', shown)
        self.assertNotRegex(shown, r'(?i)account|password|stdin')


class SetupOriginalsTest(StateTest):
    def test_original_receipt_retains_pending_values_including_no_ops(self):
        setup = load_script('metal-setup')
        current = {'UsbPorts': 'AllOff', 'GenericUsbBoot': 'Disabled', 'EmbVideo': 'Enabled'}
        pending = {'UsbPorts': 'BackOnly', 'EmbVideo': 'Enabled'}
        path = setup.save_originals('fixture-setup', current, pending,
                                    {'IPMILan.1.Enable': 'Enabled', 'Users.1.Password': 'not-copied'},
                                    m.EXPECTED_LC, {'UsbPorts': 'AllOn'})
        saved = m.read_json(path)
        self.assertEqual(saved['bios'], current)
        self.assertEqual(saved['pending'], pending)
        self.assertEqual(saved['requested'], {'UsbPorts': 'AllOn'})
        self.assertEqual(saved['manager'], {'IPMILan.1.Enable': 'Enabled'})
        self.assertEqual(saved['lc'], m.EXPECTED_LC)
        self.assertEqual(path.stat().st_mode & 0o777, 0o600)

    def test_apply_preserves_unapplied_bios_changes(self):
        setup = load_script('metal-setup')
        site = m.load_site(FIXTURES / 'redact-site.env')
        self.ready()
        current = dict(m.expected_bios(site), UsbPorts='AllOff')
        pending = {'EmbVideo': 'Disabled'}
        def get(path):
            if path == m.SYSTEM + '/Bios':
                return {'Attributes': current}
            if path == m.SYSTEM + '/Bios/Settings':
                return {'Attributes': pending}
            return {'Attributes': {}}
        with patch.object(m, 'load_site', return_value=site), patch.object(m, 'rf_get', side_effect=get), \
             patch.object(m, 'rf') as write, patch.object(m, 'force_off_and_wait', return_value=True), \
             patch.object(m, 'clear_override'):
            with self.assertRaisesRegex(SystemExit, 'unapplied BIOS settings'):
                setup.apply(SimpleNamespace(refresh=False))
        self.assertFalse(any(call.args[1] == m.SYSTEM + '/Bios/Settings' for call in write.call_args_list))
        originals = list((m.STATE / 'setup').glob('*-original.json'))
        self.assertEqual(len(originals), 1)
        self.assertEqual(m.read_json(originals[0])['pending'], pending)
        self.assertIsNone(m.read_lease())


class StagingTest(unittest.TestCase):
    def test_manager_recovery_passes_the_replacement_flag_to_the_builder(self):
        run = load_script('metal-run')
        sha = 'a' * 40
        args = run.argument_parser().parse_args([
            'install-persistent', '--kernel-only', '--recovery', '--replace-manager', '--sha', sha,
        ])
        with tempfile.TemporaryDirectory() as temporary, \
             patch.object(run.Path, 'home', return_value=Path(temporary)), \
             patch.object(run, 'host_env', return_value={}), \
             patch.object(run, 'verify_target'), \
             patch.object(run, 'in_metal', return_value=SimpleNamespace(returncode=0, stdout='{}')) as launch, \
             patch.object(run.subprocess, 'Popen') as spawn:
            self.assertEqual(run.install_persistent(args), 0)
        self.assertIn('--replace-manager', launch.call_args.args)
        self.assertEqual(spawn.call_count, 1)
        command = spawn.call_args.args[0]
        self.assertEqual(command[2], '_build')
        self.assertEqual(command[4], sha)
        self.assertIn('--replace-manager', command)

    def test_single_attempt_launches_without_a_resume_collector(self):
        run = load_script('metal-run')
        suite = 'libc,utilities'
        for options, processes in (([], ['_build', '_resume']), (['--single-attempt'], ['_build'])):
            with self.subTest(options=options), tempfile.TemporaryDirectory() as temporary, \
                 patch.object(run.Path, 'home', return_value=Path(temporary)), \
                 patch.object(run, 'host_env', return_value={}), \
                 patch.object(run, 'resolve', return_value='a' * 40), \
                 patch.object(run, 'resolve_suites', return_value=suite), \
                 patch.object(run, 'in_metal', return_value=SimpleNamespace(returncode=0, stdout='{}')) as launch, \
                 patch.object(run.subprocess, 'Popen') as spawn:
                args = run.argument_parser().parse_args(['boot', '--suite', suite, *options])
                self.assertEqual(run.boot(args), 0)
                self.assertEqual(launch.call_count, 1)
                self.assertIn(suite, launch.call_args.args)
                self.assertEqual([call.args[0][2] for call in spawn.call_args_list], processes)

    def test_screen_known_survives_suite_sequence_handoff(self):
        run = load_script('metal-run')
        args = run.argument_parser().parse_args([
            'boot', '--suite', 'gpu', '--screen-proof', '--screen-known', '/tmp/known.json'
        ])
        restored = json.loads(json.dumps(vars(args)))
        self.assertEqual(restored['screen_known'], '/tmp/known.json')

    def test_build_pushes_only_stub_sources_and_replaces_stage(self):
        run = load_script('metal-run')
        env = dict(BUILD_ROOT='/fixture', BUILD_INSTANCE='builder', METAL_INSTANCE='service',
                   BUILD_REPO='/repo', BUILD_RUST_FORK='/rust', BUILD_CACHE='/cache')
        import io
        sender = Mock(stdout=io.BytesIO(), wait=Mock(return_value=0))
        with patch.object(run, 'host_env', return_value=env), \
             patch.object(run, 'in_build', return_value=SimpleNamespace(returncode=0)) as builder, \
             patch.object(run, 'in_metal', return_value=SimpleNamespace(returncode=0, stdout='')) as service, \
             patch.object(run.runpy, 'run_path', return_value={'preempt': Mock()}), \
             patch.object(run, 'incus') as push, \
             patch.object(run.subprocess, 'Popen', return_value=sender), \
             patch.object(run.subprocess, 'run', return_value=SimpleNamespace(returncode=0)):
            self.assertEqual(run.build('20261017T000009Z-metal', 'a' * 40), 0)
        pushed = [call.args[2:4] for call in push.call_args_list if call.args[:2] == ('file', 'push')]
        expected = ['metal-build', 'metal_root.py', 'metal_probe.py', 'transfer_fixture.py',
                    'host-slots.py', 'gate-artifacts.py', 'gate-tree.py', 'effort-target-guard.py',
                    'userspace_generation.py', 'efi-stub/Cargo.toml', 'efi-stub/Cargo.lock',
                    'efi-stub/rust-toolchain.toml']
        tracked = subprocess.check_output(["git", "ls-files", "scripts/metal/efi-stub/src"],
                                          cwd=TOOLS.parents[1], text=True)
        expected += sorted(path.removeprefix("scripts/metal/") for path in tracked.splitlines()
                           if path.endswith(".rs"))
        self.assertEqual([target.split('-tools/', 1)[1] for _, target in pushed], expected)
        self.assertTrue(all(Path(source).is_file() for source, _ in pushed))
        calls = [call.args[1:] for call in service.call_args_list]
        stage = '/var/lib/breenix-metal/stage/20261017T000009Z-metal/inputs'
        self.assertLess(calls.index(('rm', '-rf', stage)), calls.index(('mkdir', '-p', stage)))
        self.assertEqual(builder.call_args_list[0].args[1:3], ('rm', '-rf'))


class CatchupTest(StateTest):
    def test_catchup_is_recorded_and_defaults_to_false(self):
        for catchup in (False, True):
            args = SimpleNamespace(id='20261017T00000' + str(int(catchup)) + 'Z-metal',
                                   mode='default', payload='image', target='main', task='',
                                   commit='a' * 40, inject=None, suite=None, nmi=False, catchup=catchup)
            with patch.object(m, 'load_site', return_value={}):
                driver = boot.Driver(args)
            driver.create_record()
            record = m.read_json(driver.dir / 'run.json')
            self.assertIs(record['catchup'], catchup)

    def test_environment_matches_run_sh(self):
        run = load_script('metal-run')
        for value, expected in [('1', True), ('YES', True), ('true', True),
                                ('0', False), ('no', False), ('false', False), ('', False)]:
            with patch.dict(os.environ, BREENIX_CATCHUP=value):
                self.assertIs(run.catchup_from_env(), expected)
        with patch.dict(os.environ, BREENIX_CATCHUP='maybe'):
            with self.assertRaises(SystemExit):
                run.catchup_from_env()


class BuildPolicyTest(unittest.TestCase):
    def test_guard_comes_from_origin_main_instead_of_the_target_tree(self):
        for catchup in (False, True):
            with self.subTest(catchup=catchup):
                self.guard_from_main(catchup)

    def guard_from_main(self, catchup):
        build = load_script('metal-build')
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            repo, remote = root / 'repo', root / 'origin.git'
            def git(*args):
                return subprocess.run(['git', *map(str, args)], check=True, capture_output=True, text=True).stdout.strip()
            git('init', '--bare', remote)
            git('init', '-b', 'main', repo)
            git('-C', repo, 'config', 'user.name', 'Fixture')
            git('-C', repo, 'config', 'user.email', 'fixture@example.invalid')
            guard = repo / 'scripts/effort-target-guard.py'
            guard.parent.mkdir()
            guard.write_text("import sys\nTARGETS = ('x86-metal',)\nsys.exit(3)\n")
            git('-C', repo, 'add', '.')
            git('-C', repo, 'commit', '-m', 'Set the policy')
            git('-C', repo, 'remote', 'add', 'origin', remote)
            git('-C', repo, 'push', 'origin', 'main')
            guard.write_text("import sys\nTARGETS = ('x86-metal',)\nsys.exit(0)\n")
            git('-C', repo, 'commit', '-am', 'Attempt to bypass the policy')
            sha = git('-C', repo, 'rev-parse', 'HEAD')
            args = SimpleNamespace(id='20261017T000011Z-metal', root=str(root), repo=str(repo), sha=sha,
                                   rust_fork=str(root / 'rust'), cache=str(root / 'cache'), catchup=catchup)
            self.assertEqual(build.outer(args), 3)


class BuildSlotTest(unittest.TestCase):
    KERNEL_ASSEMBLY = 'toolchain/kernel-assembly'
    ASM_SOURCES = ('src/syscall/entry.asm', 'src/interrupts/timer_entry.asm',
                   'src/interrupts/breakpoint_entry.asm', 'src/arch_impl/x86_64/ap_trampoline.asm')
    ASM_OBJECTS = ('syscall_entry.o', 'timer_entry.o', 'breakpoint_entry.o', 'ap_trampoline.o')

    def build_inner(self, suite, milestone=None, *, bad_kernel_digest=False, replace_manager=False):
        """Run metal-build's inner build with every subprocess faked; returns the helper and build calls."""
        build = load_script('metal-build')
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            args = SimpleNamespace(id='20261017T000012Z-metal', root=str(root), repo=str(root / 'repo'), sha='a' * 40,
                                   rust_fork=str(root / 'rust'), cache=str(root / 'cache'), stub=str(root / 'stub'),
                                   guard_target='x86-metal', features='', suite=suite, milestone=milestone,
                                   kernel_only=replace_manager, replace_manager=replace_manager)
            clone, out, tmp = build.paths(args)
            if replace_manager:
                manifest = clone / 'scripts/metal/efi-stub/Cargo.toml'
                manifest.parent.mkdir(parents=True)
                manifest.write_text('[package.metadata.breenix]\nmanager-manifest-version = 2\n')
            out.mkdir(parents=True)
            image = clone / 'target/release/build/breenix-0/out/breenix-uefi.img'
            stub = tmp / 'stub-target' / build.STUB_TARGET / 'release/metal-efi-stub.efi'
            for path in (image, stub, stub.with_name('metal-boot-manager.efi'), clone / 'testdata/ext2.img'):
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(b'bytes')
            path = clone / 'docs/efforts/path.json'
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text('fixture effort path')
            oracle = clone / 'docs/gui/provenance/gt710-contexts.json'
            oracle.parent.mkdir(parents=True, exist_ok=True)
            oracle.write_text('context oracle fixture')
            libc = clone / 'hosted-libc.so'
            libc.write_bytes(b'shared libc')
            pin = clone / 'toolchain/rust-host/hosted-libc-x86_64.json'
            pin.parent.mkdir(parents=True, exist_ok=True)
            pin.write_text(json.dumps({'sha256': build.sha256(libc)}))
            kernel_out = clone / 'target/x86_64-unknown-none/release/build/kernel-current/out'
            elf = kernel_out.parents[2] / 'deps/kernel-current'
            assembly = {'cargo_package': 'bas', 'build_host': 'x86_64-unknown-linux-gnu',
                        'rustc': 'rustc (fixture)'}
            if milestone == self.KERNEL_ASSEMBLY:
                inputs = {name: clone / 'kernel' / name for name in self.ASM_SOURCES}
                inputs.update({name: kernel_out / name for name in self.ASM_OBJECTS})
                inputs.update(bas_sha256=kernel_out / 'bas', kernel_elf_sha256=elf)
                for key, path in inputs.items():
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_bytes(key.encode())
                    assembly[key] = build.sha256(path)
                if bad_kernel_digest:
                    assembly['kernel_elf_sha256'] = '0' * 64
                (kernel_out / 'kernel-assembly.record').write_text(
                    ''.join(f'{key}={value}\n' for key, value in assembly.items()))
                # A newer unrelated image and receipt must not become the selected payload.
                stale = image.parents[2] / 'breenix-stale/out/breenix-uefi.img'
                stale.parent.mkdir(parents=True)
                stale.write_bytes(b'stale')
            order = []
            def run(command, **options):
                if command == ['git', 'rev-parse', 'HEAD']:
                    self.assertEqual(options['cwd'], clone)
                    return SimpleNamespace(stdout=args.sha + '\n')
                if str(clone / 'scripts/create_ext2_disk.sh') == command[0]:
                    order.append(command)
                    Path(command[command.index('--output') + 1]).write_bytes(b'toolchain fixture')
                else:
                    order.append(command[2:])
                return SimpleNamespace(returncode=0, stdout=str(root / 'cargo-home') + '\n')
            def call(command, **options):
                order.append(command)
                if replace_manager and command[:3] == ['cargo', 'build', '--release'] and build.STUB_TARGET in command:
                    order.append(('efi-source', Path(options['cwd'])))
                if command[-1:] == ['--dynamic']:
                    pinned_libc = (options.get('env') or build.os.environ).get('BREENIX_KD_LIBC_INPUT')
                    order.append(('dynamic-libc-input', pinned_libc))
                    kd = clone / 'userspace/programs/target/kd'
                    kd.mkdir(parents=True)
                    (kd / 'ld-breenix.so').write_bytes(b'loader')
                    (kd / 'libc.so').write_bytes(Path(pinned_libc).read_bytes() if pinned_libc else b'libc')
                if command[:4] == ['cargo', 'build', '--release', '--bin'] and command[4] == 'qemu-uefi':
                    options_env = options.get('env', build.os.environ)
                    order.append(('assembler', options_env.get('BREENIX_KERNEL_ASSEMBLER')))
                    if '--message-format=json-render-diagnostics' in command:
                        pair = [('kernel', clone / 'kernel/Cargo.toml', elf, kernel_out),
                                ('qemu-uefi', clone / 'Cargo.toml', clone / 'target/release/qemu-uefi', image.parent)]
                        for name, manifest, executable, out_dir in pair:
                            package = str(manifest.parent)
                            for message in (
                                dict(reason='compiler-artifact', package_id=package,
                                     target={'name': name, 'kind': ['bin']}, manifest_path=str(manifest),
                                     executable=str(executable)),
                                dict(reason='build-script-executed', package_id=package, out_dir=str(out_dir)),
                            ):
                                print(json.dumps(message), file=options['stdout'])
                if command[0] == str(clone / 'scripts/build-toolchain.sh'):
                    bundle = Path(command[command.index('--output') + 1])
                    bundle.mkdir()
                    record = {'commit': args.sha}
                    if '--kernel-assembly-record' in command:
                        path = Path(command[command.index('--kernel-assembly-record') + 1])
                        record['kernelAssembly'] = dict(line.split('=', 1) for line in path.read_text().splitlines())
                    if any(isinstance(call, list) and '--toolchain-companions' in call for call in order):
                        (bundle / 'toolchain-scratch.img').write_bytes(b'BusyBox scratch fixture')
                    (bundle / 'build.json').write_text(json.dumps(record))
                if command[1:2] == [str(clone / 'scripts/sdk-suite.py')]:
                    Path(command[-1]).write_bytes(b'staged')
                    work = options['env']['TMPDIR']
                    order.append(('sdk-work', work, Path(work).is_dir()))
                return 0
            with patch.dict(build.os.environ, CARGO_BUILD_JOBS='4', BREENIX_HOSTED_LIBC=str(libc)), \
                 patch.object(build.subprocess, 'run', side_effect=run), \
                 patch.object(build.subprocess, 'call', side_effect=call), \
                 patch.object(build.subprocess, 'check_output', return_value='{}'):
                self.assertEqual(build.inner(args), 0)
            built = json.loads((out / 'build.json').read_text())
            self.assertEqual((out / 'definition/docs/efforts/path.json').read_text(), 'fixture effort path')
            self.assertEqual((out / 'definition/docs/gui/provenance/gt710-contexts.json').read_text(), 'context oracle fixture')
            built['builtRoot'] = (clone / 'testdata/ext2.img').read_bytes()
            built['clone'] = str(clone)
            if milestone == self.KERNEL_ASSEMBLY:
                built['expectedKernelAssembly'] = assembly
                scratch = out / 'toolchain-scratch.img'
                built['scratch'] = scratch.read_bytes() if scratch.is_file() else None
            built_root = None if replace_manager else (out / 'ext2.img').read_bytes()
            return build, clone, tmp, order, built_root, built

    def test_replacement_manager_build_uses_the_requested_clone(self):
        _, clone, _, order, _, built = self.build_inner('', replace_manager=True)
        self.assertEqual([entry for entry in order if isinstance(entry, tuple) and entry[0] == 'efi-source'],
                         [('efi-source', clone / 'scripts/metal/efi-stub')])
        self.assertEqual(built['manager']['sourceCommit'], built['commit'])
        self.assertEqual(built['manager']['manifestVersion'], 2)

    def test_one_metal_build_lease_covers_a_single_userspace_build_and_the_kernel(self):
        build, clone, tmp, order, root, built = self.build_inner('')
        helper = [call for call in order if isinstance(call, list) and call[:1] not in ([sys.executable], ['cargo'])]
        calls = [call for call in order if isinstance(call, list) and call not in helper]
        self.assertEqual(helper, [['cargo-home', str(Path.home() / '.cargo'), str(clone / 'target')],
                                  ['acquire', 'metal-build'], ['release', 'metal-build']])
        # The deployed helpers beside metal-build, not the commit's copies.
        self.assertEqual(calls[0][1:], [str(build.ARTIFACTS), '--metal', str(clone), str(tmp / 'logs')])
        self.assertFalse(build.ARTIFACTS.is_relative_to(clone))
        self.assertEqual(calls[1][:3], ['cargo', 'build', '--release'])
        self.assertEqual(len(calls), 3)
        self.assertEqual((root, built['suite']), (b'bytes', None))

    def test_kernel_assembly_selection_passed_explicitly(self):
        with patch.dict(os.environ, BREENIX_KERNEL_ASSEMBLER='nasm'):
            _, clone, _, order, _, built = self.build_inner('toolchain,processes,signals,time', self.KERNEL_ASSEMBLY)
            self.assertEqual(os.environ['BREENIX_KERNEL_ASSEMBLER'], 'nasm')
        self.assertIn(('assembler', 'bas'), order)
        for script in ('build-toolchain.sh', 'create_ext2_disk.sh'):
            command = next(call for call in order if isinstance(call, list)
                           and str(clone / 'scripts' / script) in call)
            self.assertEqual(command[command.index('--milestone') + 1], self.KERNEL_ASSEMBLY)
        self.assertEqual(built['uefi']['sha256'], hashlib.sha256(b'bytes').hexdigest())

    def test_kernel_assembly_record_in_build_json(self):
        _, _, _, _, _, built = self.build_inner('toolchain,processes,signals,time', self.KERNEL_ASSEMBLY)
        self.assertEqual(built.get('kernelAssembly'), built['expectedKernelAssembly'])
        self.assertEqual(built.get('kernelAssembly'), built['toolchain'].get('kernelAssembly'))
        with self.assertRaisesRegex(ValueError, 'kernel ELF'):
            self.build_inner('toolchain', self.KERNEL_ASSEMBLY, bad_kernel_digest=True)

    def test_kernel_assembly_sequence_has_busybox_scratch_and_time_to_run(self):
        suite = 'toolchain,processes,signals,time'
        _, _, _, _, _, built = self.build_inner(suite, self.KERNEL_ASSEMBLY)
        self.assertEqual(built['scratch'], b'BusyBox scratch fixture')
        root = TOOLS.parents[1]
        allowances = (root / 'libs/libbreenix/src/suite.rs').read_text()
        default = int(re.search(r'DEFAULT_CASE_LIMIT_MS: u64 = ([\d_]+);', allowances)[1])
        named = {(name, case): int(ms) for name, case, ms in
                 re.findall(r'\("([^"]+)", "([^"]+)", ([\d_]+)\)', allowances)}
        args = SimpleNamespace(mode='suite', suite=suite, milestone=self.KERNEL_ASSEMBLY, payload='image')
        budget = 0
        for name in boot.suites(args):
            manifest = json.loads((root / f'docs/suites/{name}.json').read_text())
            limits = [named.get((name, f'{category["id"]}/{case["id"]}'), default)
                      for category in manifest['categories'] for case in category['cases']]
            self.assertLessEqual(max(limits), 60000, name)
            minimum = (sum(limits) * 5 + 3999) // 4000
            self.assertGreaterEqual(boot.mode_deadline_seconds(args, name), minimum, name)
            budget += minimum
        self.assertGreaterEqual(boot.ceiling_seconds(args), budget)

    def test_the_sdk_suite_stages_its_root_under_the_build_lease(self):
        _, clone, _, order, root, built = self.build_inner('sdk')
        staging = next(i for i, call in enumerate(order) if call[1:2] == [str(clone / 'scripts/sdk-suite.py')])
        self.assertEqual(order[staging][2:5], ['--arch', 'x86_64', '--image'])
        self.assertLess(order.index(['acquire', 'metal-build']), staging)
        self.assertLess(staging, order.index(['release', 'metal-build']))
        # The staged copy is the root delivered; the built root is left as it is.
        self.assertEqual((root, built['builtRoot'], built['suite']), (b'staged', b'bytes', 'sdk'))
        # The harness's work folder holds neither the checkout's path nor the builder's home, which it scans for.
        _, work, existed = order[staging + 1]
        self.assertTrue(existed)
        self.assertFalse(Path(work).exists())
        self.assertNotIn(built['clone'], work)
        self.assertNotIn(str(Path.home()), work)

    def test_combined_rustc_dynamic_build_uses_the_pinned_libc(self):
        with patch.object(sys, 'platform', 'darwin'):
            _, clone, _, order, _, _ = self.build_inner('rustc,dynamic')
            self.assertIn(('dynamic-libc-input', str((clone / 'hosted-libc.so').resolve())), order)
            _, _, _, order, _, _ = self.build_inner('dynamic')
            self.assertIn(('dynamic-libc-input', None), order)


class PublicRepositoryTest(unittest.TestCase):
    def test_tools_carry_no_site_values(self):
        """Detect numeric IPv4, colon-form MAC and common home-path literals; names require human review."""
        root = TOOLS.parents[1]
        tracked = subprocess.check_output(
            ['git', 'ls-files', '-z', 'scripts/metal'], cwd=root, text=True,
        )
        paths = [root / name for name in tracked.split('\0')
                 if name and 'fixtures' not in Path(name).parts]
        paths.append(root / 'docs/metal/README.md')
        for path in paths:
            text = path.read_text(errors='replace')
            if path == TOOLS / 'transfer-hostssh':
                # QEMU's documented user-mode gateway is allowed at this named declaration only.
                text = re.sub(r"^QEMU_PEER = '10\.0\.2\.2'$", "", text, flags=re.M)
            if path == TOOLS.parents[1] / 'docs' / 'metal' / 'README.md':
                # This exact FADT citation is a specification section.
                text = text.replace('ACPI 6.5 section\n4.8.3.6)', 'ACPI 6.5 section)')
            for match in re.finditer(r'\b\d{1,3}(?:\.\d{1,3}){3}\b', text):
                self.assertIn(match.group(0), ('127.0.0.1', '0.0.0.0', '255.255.255.0'), f'{path.name}: {match.group(0)}')
            self.assertIsNone(re.search(r'([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}', text), path.name)
            self.assertIsNone(re.search(r'/Users/\w|/home/\w', text), path.name)


if __name__ == '__main__':
    import metal_root
    try:
        metal_root.require_e2fsprogs('mke2fs', 'debugfs')
    except ValueError as error:
        raise SystemExit(str(error)) from None
    unittest.main()
