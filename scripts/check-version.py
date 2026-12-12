"""Validate a release tag without rewriting manifests."""
import json
import re
import sys
import tomllib
from pathlib import Path

tag = sys.argv[1]
if not re.fullmatch(r'v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)', tag):
    sys.exit('Expected a vMAJOR.MINOR.PATCH tag')
version = tag[1:]


def check(label, actual):
    if actual != version:
        sys.exit(f'{label} has version {actual}, expected {version}')


for file in ('package.json', 'web/package.json', 'src-tauri/tauri.conf.json'):
    check(file, json.loads(Path(file).read_text())['version'])
workspace = tomllib.loads(Path('Cargo.toml').read_text())['workspace']
check('workspace', workspace['package']['version'])
locked = tomllib.loads(Path('Cargo.lock').read_text())['package']
for member in workspace['members']:
    package = tomllib.loads((Path(member) / 'Cargo.toml').read_text())['package']
    if package['version'] != {'workspace': True}:
        check(member, package['version'])
    versions = [p['version'] for p in locked if p['name'] == package['name'] and 'source' not in p]
    if versions != [version]:
        sys.exit(f'{member} missing or inconsistent in Cargo.lock')
if f'echo "rebased {version}"' not in Path('scripts/rebased').read_text():
    sys.exit('Launcher version mismatch')
