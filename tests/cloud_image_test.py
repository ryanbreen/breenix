#!/usr/bin/env python3
"""The parts of the cloud image and of its QEMU machine that need neither a build nor a boot."""
from importlib.machinery import SourceFileLoader
from importlib.util import module_from_spec, spec_from_loader
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'scripts'))
import vm_gpt


def load(name):
    loader = SourceFileLoader(name.replace('-', '_'), str(ROOT / 'scripts/cloud' / name))
    module = module_from_spec(spec_from_loader(loader.name, loader))
    loader.exec_module(module)
    return module


sys.dont_write_bytecode = True
image, machine, update = load('google-image'), load('run-qemu'), load('update-kernel')
KEY = 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI' + 'A' * 43 + ' someone@somewhere'


class Site(unittest.TestCase):
    def read(self, **fields):
        values = {'HOST_NAME': 'web', 'OPERATOR_USER': 'admin', 'OPERATOR_SSH_PUBLIC_KEY': KEY, **fields}
        with tempfile.NamedTemporaryFile('w') as file:
            file.write(''.join(f'{key}={value}\n' for key, value in values.items()))
            file.flush()
            return image.read_site(file.name)

    def test_no_password_works_unless_a_hash_is_given(self):
        self.assertEqual(self.read()['password'], '!')
        self.assertEqual(self.read()['NAME_SERVERS'], ['169.254.169.254'])
        hashed = '$6$salt$' + 'a' * 86
        self.assertEqual(self.read(OPERATOR_PASSWORD_HASH=hashed)['password'], hashed)

    def test_a_password_a_private_key_and_a_wrong_field_are_refused(self):
        for fields in ({'OPERATOR_PASSWORD_HASH': 'secret'}, {'OPERATOR_USER': 'root'}, {'HOST_NAME': 'a b'},
                       {'OPERATOR_SSH_PUBLIC_KEY': '-----BEGIN OPENSSH PRIVATE KEY-----'}, {'PASSWORD': 'secret'}):
            with self.assertRaises(ValueError):
                self.read(**fields)


class Disk(unittest.TestCase):
    def test_the_partitions_fill_the_disk_and_the_table_reads_back(self):
        layout = image.partitions(10 << 30, 2 << 30)
        end = 2048
        for role in image.ROLES:
            _, first, count = layout['parts'][role]
            self.assertEqual((first, first % 2048, count % 2048), (end, 0, 0))
            end = first + count
        self.assertLessEqual(end, layout['sectors'] - vm_gpt.TABLE_SECTORS - 1)
        backup, primary = vm_gpt.copies(layout, image.ROLES)
        self.assertEqual(primary[0][1], backup[0][1])
        self.assertEqual(primary[1][0], 512)
        self.assertEqual(backup[1][0], (layout['sectors'] - 1) * 512)

    def test_a_kernel_goes_only_to_the_efi_partition_of_a_cloud_machine(self):
        def first_sectors(layout, roles=image.ROLES, **parts):
            layout = dict(layout, parts={**layout['parts'], **parts})
            disk = bytearray(update.TABLE)
            for offset, data in vm_gpt.copies(layout, roles)[1]:
                disk[offset:offset + len(data)] = data
            return bytes(disk)
        layout = image.partitions(10 << 30, 2 << 30)
        table = first_sectors(layout)
        self.assertEqual(update.read_table(table), {role: tuple(part) for role, part in layout['parts'].items()})
        guid, first, count = layout['parts']['esp']
        damaged = bytearray(table)
        damaged[2 * 512 + 40] ^= 1
        for wrong in (bytes(update.TABLE), table[:-512], bytes(damaged), first_sectors(layout, image.ROLES[::-1]),
                      first_sectors(layout, image.ROLES[:2]), first_sectors(layout, esp=[guid, first + 2048, count]),
                      first_sectors(layout, esp=[guid, first, count - 2048])):
            with self.assertRaises(ValueError):
                update.read_table(wrong)
        cloud = update.Machine('')
        for start, right in ((first, True), (first + 2048, False)):
            answers = {'sudo': table, 'cat /proc': b'259 1 524288 disk0p1\n', 'cat /sys/': b'%d\n' % start}
            cloud.run = lambda command: next(said for begin, said in answers.items() if command.startswith(begin))
            if right:
                self.assertEqual(cloud.table()['esp'], (guid, first, count))
            else:
                self.assertRaisesRegex(ValueError, 'at sector 4096', cloud.table)

    def test_the_kernel_that_answers_is_compared_with_the_one_that_was_sent(self):
        commit = '0123456789abcdef' * 2 + '01234567'
        line = b'Breenix version 6.12.0-breenix (kernel) (rustc nightly) #1 commit='
        self.assertEqual(update.commit_of(b'\0' + line + commit.encode() + b'\n\0'), commit)
        self.assertIsNone(update.commit_of(line + b'unknown\n'))
        for other, same in ((commit, True), (commit[:12], True), (commit[::-1], False), (commit + '-dirty', False),
                            ('unknown', False)):
            self.assertEqual(update.same_commit(commit, other), same)

    def test_the_used_part_of_a_volume_ends_at_its_last_mebibyte_with_data(self):
        with tempfile.NamedTemporaryFile() as file:
            file.write(b'a' + bytes((3 << 20) - 2) + b'b' + bytes(5 << 20))
            file.flush()
            self.assertEqual(len(update.used(Path(file.name))), 3 << 20)

    def test_a_machine_without_a_screen_starts_the_console_sshd_and_the_clock(self):
        table = (ROOT / 'libs/libbreenix/src/service-tables/x86_64').read_text()
        names = [line[1:-1] for line in image.left_out.services(table).splitlines() if line.startswith('[')]
        self.assertEqual(names, ['syslogd', 'sshd', 'blogd', 'cron', 'atd', 'ntp', 'getty-console'])
        self.assertIn('[sshd]\ncommand = /usr/sbin/sshd -D\nneeds = entropy\n', image.left_out.services(table))

    def test_a_sync_leaves_out_the_tests_and_what_the_machine_has_of_its_own_in_etc(self):
        kept = ['/bin/ls', '/usr/bin/teapot', '/usr/libexec/breenix/bracket', '/usr/share/doc/breenix',
                '/usr/share/factory/etc', '/usr/share/factory/etc/profile', '/usr/share/factory/etc/cron.d/passwd']
        dropped = ['/sbin/suite-files', '/usr/bin/fixtured', '/usr/bin/btest', '/usr/libexec/breenix/dup_test',
                   '/usr/libexec/breenix/fork_smoke', '/usr/libexec/breenix/first-look',
                   '/usr/libexec/breenix/test/a', '/usr/share/factory/etc/passwd',
                   '/usr/share/factory/etc/breenix/sntp-servers']
        self.assertEqual([path for path in kept + dropped if image.left_out.left_out(path)], dropped)

    def test_only_a_caller_that_says_so_gets_the_service_table(self):
        # A bdev from before --services installs what it gets as it is, with the services of the home network.
        table = '/usr/share/factory/etc/breenix/services\n'

        def said(*options):
            return subprocess.run([sys.executable, ROOT / 'scripts/cloud/left_out.py', *options], input='/bin/ls\n' + table,
                                  capture_output=True, text=True, check=True).stdout
        self.assertEqual(said(), table)
        self.assertEqual(said('--takes-services'), '')

    def test_the_old_names_of_the_web_server_and_the_certificate_tool_are_links(self):
        pages = [('/usr/share/man/man5', 'teapot.conf.5'), ('/usr/share/man/man8', 'teapot.8'),
                 ('/usr/share/man/man1', 'waxseal.1'), ('/usr/share/man/man1', 'ls.1')]
        self.assertEqual(dict(image.old_names({'ls', 'teapot', 'waxseal'}, pages)), {
            '/usr/bin/nginx': 'teapot', '/bin/nginx': '../usr/bin/nginx',
            '/usr/share/man/man5/nginx.conf.5': 'teapot.conf.5', '/usr/share/man/man8/nginx.8': 'teapot.8',
            '/usr/bin/certbot': 'waxseal', '/bin/certbot': '../usr/bin/certbot',
            '/usr/share/man/man1/certbot.1': 'waxseal.1'})

    def test_a_root_keeps_its_own_settings_for_sshd_and_one_without_gets_the_images(self):
        mke2fs, = image.metal_root.require_e2fsprogs('mke2fs')
        shipped = image.SSHD_SETTINGS.read_text()
        for own, expected in ((None, shipped), ('Port 2222\n', 'Port 2222\n')):
            with self.subTest(own=own), tempfile.TemporaryDirectory() as folder:
                tree, volume = Path(folder) / 'tree', Path(folder) / 'root.img'
                (tree / 'etc/ssh').mkdir(parents=True)
                if own:
                    (tree / 'etc/ssh/sshd_config').write_text(own)
                subprocess.run([mke2fs, '-q', '-t', 'ext2', '-d', str(tree), str(volume), '4M'], check=True,
                               capture_output=True)
                root = image.Ext2(volume)
                image.sshd_settings(root)
                self.assertEqual(root.ask('cat ' + image.SSHD_CONFIG).decode(), expected)

    def test_a_private_key_is_seen_and_a_program_that_reads_keys_is_not(self):
        first, last = b'-----BEGIN OPENSSH PRIVATE KEY-----', b'-----END OPENSSH PRIVATE KEY-----'
        with tempfile.TemporaryDirectory() as folder:
            volume = Path(folder, 'volume')
            for text, key in ((first + last, False), (first + b'\n' + b'A' * 70 + b'\n' + last, True)):
                # Across the end of a chunk.
                volume.write_bytes(bytes((1 << 24) - 20) + text)
                self.assertEqual(image.holds_private_key(volume), key)


class Network(unittest.TestCase):
    def answer(self, options):
        payload = bytes(236) + b'\x63\x82\x53\x63' + options
        udp = struct.pack('>HHHH', 67, 68, 8 + len(payload), 0x1234) + payload
        header = bytearray(struct.pack('>BBHHHBBH4s4s', 0x45, 0, 20 + len(udp), 1, 0, 64, 17, 0,
                                       bytes((10, 0, 2, 2)), b'\xff' * 4))
        struct.pack_into('>H', header, 10, machine.checksum(bytes(header)))
        return bytes(12) + b'\x08\x00' + bytes(header) + udp

    def test_a_dhcp_answer_gets_a_netmask_of_32_bits_and_the_routes(self):
        router = bytes((10, 0, 2, 2))
        frame = machine.like_google(self.answer(b'\x35\x01\x05\x01\x04\xff\xff\xff\x00\x03\x04' + router + b'\xff'))
        self.assertEqual(machine.checksum(frame[14:34]), 0)
        self.assertEqual(struct.unpack('>H', frame[16:18])[0], len(frame) - 14)
        options = frame[42 + 240:]
        self.assertTrue(options.startswith(b'\x35\x01\x05\x01\x04\xff\xff\xff\xff'))
        self.assertIn(b'\x1a\x02' + struct.pack('>H', 1460), options)
        self.assertIn(b'\x79\x0e\x20' + router + bytes(4) + b'\x00' + router, options)

    def test_other_frames_pass_as_they_are(self):
        for frame in (bytes(60), self.answer(b'\x35\x01\x06\xff')):
            self.assertEqual(machine.like_google(frame), frame)


if __name__ == '__main__':
    unittest.main()
