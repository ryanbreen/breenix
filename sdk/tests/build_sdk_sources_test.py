"""Check the SDK builder's source list without running its build stages."""

from pathlib import Path
import re
import shlex
import unittest

ROOT = Path(__file__).resolve().parents[2]


class BuildSdkSourcesTest(unittest.TestCase):
    def test_builder_scripts_are_archived(self):
        script = (ROOT / 'scripts/build-sdk.sh').read_text()
        archive_section = script.split('# The commit\'s sources the stages read.\n', 1)[1]
        source_list = archive_section.split('for path in ', 1)[1].split('; do', 1)[0]
        sources = set(shlex.split(source_list.replace('\\\n', ' ')))

        reference = re.compile(r'\$(?:SDK_ROOT|\{SDK_ROOT\})/(scripts/[\w./-]+)')
        referenced = set()
        for path in (ROOT / 'sdk/builder').rglob('*'):
            if path.is_file() and path.suffix != '.pyc':
                referenced.update(reference.findall(path.read_text()))

        self.assertTrue(referenced, 'no SDK builder script references found')
        self.assertEqual(
            sorted(referenced - sources), [],
            'SDK builder scripts missing from the build-sdk.sh source list',
        )


if __name__ == '__main__':
    unittest.main()
