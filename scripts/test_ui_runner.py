import os
from pathlib import Path
import subprocess
import tempfile
import unittest


RUNNER = Path(__file__).with_name('run-ui-tests.sh')


class RunnerTest(unittest.TestCase):
    def run_scenario(self, mode):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            pilot = root / 'pilot'
            pilot.write_text('''#!/usr/bin/env python3
import json, os, pathlib, sys
args = sys.argv[1:]
root = pathlib.Path(os.environ['MOCK_ROOT'])
if args[0] == 'windows':
    if os.environ['MOCK_MODE'] == 'invalid':
        print('invalid')
    else:
        labels = [] if os.environ['MOCK_MODE'] == 'missing' else ['diff-old']
        if (root / 'ran').exists() and os.environ['MOCK_MODE'] == 'new':
            labels.append('diff-new')
        print(json.dumps({'windows': [{'label': label} for label in labels]}))
elif args[0] == 'run':
    (root / 'ran').touch()
''')
            pilot.chmod(0o755)
            env = dict(os.environ, TAURI_PILOT=str(pilot), UI_TEST_KEEP_FIXTURE='1',
                       UI_TEST_SCREENSHOTS=str(root / 'screenshots'), MOCK_ROOT=temp, MOCK_MODE=mode,
                       UI_TEST_ISOLATED='1', TAURI_PILOT_SOCKET=str(root / 'pilot.sock'))
            return subprocess.run(['bash', str(RUNNER), '04'], env=env, capture_output=True, text=True)

    def test_new_window_passes(self):
        result = self.run_scenario('new')
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_old_window_cannot_pass(self):
        result = self.run_scenario('old')
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_missing_window_cannot_pass(self):
        result = self.run_scenario('missing')
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_invalid_enumeration_fails(self):
        result = self.run_scenario('invalid')
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)


if __name__ == '__main__':
    unittest.main()
