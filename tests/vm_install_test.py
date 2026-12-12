#!/usr/bin/env python3
"""Exercise the install console protocol using recorded guest messages."""
import hashlib
import importlib.util
import json
import tempfile
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location('vm_install', Path(__file__).resolve().parents[1] / 'scripts/vm_install.py')
install = importlib.util.module_from_spec(spec)
spec.loader.exec_module(install)


class InstallTranscriptTest(unittest.TestCase):
    def test_answer_once_and_complete(self):
        protocol = install.InstallProtocol('old', 'prior', 'pending')
        sent = []
        for line in ('booting', '[persistent] recovered slot references needed',
                     '[persistent] recovered slot references needed',
                     '[persistent] install complete: files=1 dirs=2 links=0 hard-links=0 bytes=3 left-out=0'):
            protocol.feed(line, sent.append)
        self.assertEqual(sent, [b'BREENIX-SLOTS-1 old prior pending\n'])
        self.assertEqual(protocol.outcome, 'success')

    def test_failure_and_empty_slots(self):
        protocol = install.InstallProtocol('flat', 'empty', 'empty')
        sent = []
        protocol.feed('[persistent] recovered slot references needed', sent.append)
        protocol.feed('[persistent] install failed: copy failed', sent.append)
        self.assertEqual(sent, [b'BREENIX-SLOTS-1 flat empty empty\n'])
        self.assertEqual(protocol.outcome, 'failure')

    def test_prepare_and_publish_sealed_candidate(self):
        with tempfile.TemporaryDirectory() as directory:
            run = Path(directory)
            image, kernel = b'candidate image', b'candidate kernel'
            (run / 'candidate.img').write_bytes(image)
            (run / 'candidate-kernel').write_bytes(kernel)
            candidate = {'generation': 'vm-new', 'imageSha256': hashlib.sha256(image).hexdigest(),
                         'kernelSha256': hashlib.sha256(kernel).hexdigest()}
            (run / 'candidate.json').write_text(json.dumps(candidate))
            current = {'kernel': 'old-kernel', 'kernelSha256': 'a' * 64, 'userland': 'old'}
            (run / 'slots.json').write_text(json.dumps({'current': current, 'previous': None, 'next': None}))
            install.prepare(run)
            self.assertEqual((run / 'boot-intent').read_text(),
                             'BREENIX-BOOT 2\ntarget persistent-install\nuserland vm-new\nprevious-userland old\n')
            # The host stands in for the firmware, which stages NEXT before the
            # installer runs: the installer recovers NEXT as the install generation.
            self.assertEqual((run / 'install-references').read_text(), 'old empty vm-new')
            self.assertEqual((run / 'install-root.img').read_bytes(), image)
            install.publish(run)
            record = install.publish_record(run)
            self.assertEqual(record['current'], current)
            self.assertEqual(record['next']['userland'], 'vm-new')
            # The installer reclaims a recorded NEXT it is not told about, so a
            # staged NEXT must be promoted or rolled back first.
            (run / 'slots.json').write_text(json.dumps(record))
            with self.assertRaisesRegex(ValueError, 'NEXT is already staged'):
                install.prepare(run)
            (run / 'slots.json').write_text(json.dumps({'current': current, 'previous': None, 'next': None}))
            (run / 'candidate.img').write_bytes(b'tampered')
            with self.assertRaises(ValueError):
                install.prepare(run)

    def test_first_install_names_flat_and_the_generation(self):
        with tempfile.TemporaryDirectory() as directory:
            run = Path(directory)
            image, kernel = b'first image', b'first kernel'
            (run / 'candidate.img').write_bytes(image)
            (run / 'candidate-kernel').write_bytes(kernel)
            (run / 'candidate.json').write_text(json.dumps({
                'generation': 'vm-first', 'imageSha256': hashlib.sha256(image).hexdigest(),
                'kernelSha256': hashlib.sha256(kernel).hexdigest()}))
            install.prepare(run)
            # A flat root has no image baseline, and the installer seeds shared state from the
            # new image, so it refuses until told to carry the flat root's paths (local.rs).
            self.assertEqual((run / 'install-references').read_text(), 'flat empty vm-first carry-local')
            self.assertEqual((run / 'boot-intent').read_text(),
                             'BREENIX-BOOT 2\ntarget persistent-install\nuserland vm-first\n')

    def test_failed_first_next_rolls_back_to_the_flat_root(self):
        # A first NEXT that fails verification (upgrade-no-ssh) has no CURRENT to fall
        # back to: rollback returns the run to the flat build root, and a replacement installs.
        with tempfile.TemporaryDirectory() as directory:
            run = Path(directory)
            image, kernel = b'first image', b'deliberately invalid verification kernel\n'
            (run / 'candidate.img').write_bytes(image)
            (run / 'candidate-kernel').write_bytes(kernel)
            (run / 'candidate.json').write_text(json.dumps({
                'generation': 'vm-first', 'imageSha256': hashlib.sha256(image).hexdigest(),
                'kernelSha256': hashlib.sha256(kernel).hexdigest()}))
            install.prepare(run)
            install.publish(run)
            install.vm_slots.write(run, install.publish_record(run))
            install.vm_slots.rollback(run)
            self.assertIsNone(install.vm_slots.select(run, 'current'))
            (run / 'candidate.json').write_text(json.dumps({
                'generation': 'vm-second', 'imageSha256': hashlib.sha256(image).hexdigest(),
                'kernelSha256': hashlib.sha256(kernel).hexdigest()}))
            install.prepare(run)
            self.assertEqual((run / 'install-references').read_text(), 'flat empty vm-second carry-local')

    def test_carry_local_is_sent_after_the_references(self):
        protocol = install.InstallProtocol('flat', 'empty', 'vm-first', 'carry-local')
        sent = []
        protocol.feed('[persistent] recovered slot references needed', sent.append)
        self.assertEqual(sent, [b'BREENIX-SLOTS-1 flat empty vm-first carry-local\n'])


if __name__ == '__main__':
    unittest.main()
