import os
from pathlib import Path
import subprocess
import tempfile
import unittest


SCRIPT = Path(__file__).with_name('create-ui-fixture-repo.sh')


class FixtureSafetyTest(unittest.TestCase):
    def test_paths_and_sentinels(self):
        with tempfile.TemporaryDirectory(dir='/tmp') as temp, tempfile.TemporaryDirectory() as outside:
            base = Path(temp)
            external = Path(outside)
            sentinel = external / 'sentinel'
            sentinel.write_text('keep')
            good = base / 'rebased-ui-fixture-good'
            def run(path):
                return subprocess.run(['bash', str(SCRIPT), str(path)], capture_output=True, text=True)
            self.assertEqual(run(good).returncode, 0)
            self.assertEqual(run(good).returncode, 0)
            self.assertTrue((good / '.git').is_dir())

            (base / 'escape').symlink_to(external, target_is_directory=True)
            self.assertNotEqual(run(base / 'escape' / 'rebased-ui-fixture-escape').returncode, 0)
            self.assertNotEqual(run('/tmp/../' + str(external).lstrip('/') + '/rebased-ui-fixture-out').returncode, 0)
            link = base / 'rebased-ui-fixture-link'
            link.symlink_to(good, target_is_directory=True)
            self.assertNotEqual(run(str(link) + '/').returncode, 0)
            self.assertTrue((good / '.git').is_dir())
            self.assertEqual(sentinel.read_text(), 'keep')


if __name__ == '__main__':
    unittest.main()
