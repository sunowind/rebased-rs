"""Collect notices from the locked dependency trees for a desktop bundle."""
import argparse
import json
from pathlib import Path
import subprocess
import sys


def output(*args):
    return json.loads(subprocess.check_output(args))


# Some crates ship the license text only in their upstream repository.
fallback = {
    "whatisinternet/inflector": "licenses/inflector.txt",
    "dropbox/rust-alloc-no-stdlib": "licenses/rust-alloc-no-stdlib.txt",
    "madsmtm/objc2": "licenses/objc-mit.txt",
    "specta-rs/specta": "licenses/specta.txt",
    "specta-rs/tauri-specta": "licenses/specta.txt",
    "mpiton/tauri-pilot": ".agents/skills/tauri-pilot/LICENSE",
    "tauri-apps/tauri": "LICENSE",
}
# Windows crates below omit the license text from their published archives.
# The versions and SPDX values must match the audited upstream source commits.
reviewed_crate_licenses = {
    # DoumanAsh/clipboard-win@a71229f8eab05000491982a0e6b4b3e66b3e0c6c
    ("clipboard-win", "5.5.0", "DoumanAsh/clipboard-win", "BSL-1.0"): "licenses/clipboard-win-5.5.0.txt",
    # wravery/webview2-rs@edc2caf886175ccaebe86078c9cfe1ae2a187328
    ("webview2-com", "0.39.1", "wravery/webview2-rs", "MIT"): "licenses/webview2-rs.txt",
    ("webview2-com-sys", "0.39.1", "wravery/webview2-rs", "MIT"): "licenses/webview2-rs.txt",
    # wravery/webview2-rs@dffa41a8a46d3f5565eefbff2de57d38d399f158 (same text)
    ("webview2-com-macros", "0.8.1", "wravery/webview2-rs", "MIT"): "licenses/webview2-rs.txt",
}
texts = {}


def collect(package, directory, source):
    name = package['name']
    paths = sorted(p for p in directory.iterdir() if p.is_file() and
                   p.name.lower().startswith(('license', 'licence', 'copying', 'notice')))
    if not paths:
        repo = (package.get('repository') or '').removeprefix('https://github.com/')
        reviewed = reviewed_crate_licenses.get((name, package['version'], repo, package.get('license')))
        if repo == 'servo/stylo' and package['license'] == 'MPL-2.0':
            paths = [mpl]
        elif reviewed:
            paths = [Path(reviewed)]
        elif repo in fallback:
            paths = [Path(fallback[repo])]
        else:
            raise ValueError(f'Missing license for {name}')
    label = f"{name} {package['version']} ({package.get('license') or 'see below'})\n{source}"
    for path in paths:
        texts.setdefault(path.read_text().strip(), set()).add(label)


def frontend(tree):
    for dep in tree.get('dependencies', {}).values():
        directory = Path(dep['path'])
        package = json.loads((directory / 'package.json').read_text())
        source = f"https://www.npmjs.com/package/{package['name']}/v/{package['version']}"
        collect(package, directory, source)
        frontend(dep)


parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--target', default='aarch64-apple-darwin')
parser.add_argument('--frontend-stdin', action='store_true',
                    help='read the pnpm JSON listing from stdin')
args = parser.parse_args()
frontend_tree = json.load(sys.stdin) if args.frontend_stdin else output(
    'pnpm', '--dir', 'web', 'list', '--prod', '--depth', 'Infinity', '--json')
frontend(frontend_tree[0])
packages = output('cargo', 'metadata', '--locked', '--format-version', '1',
                  '--filter-platform', args.target)['packages']
mpl = next(Path(p['manifest_path']).parent / 'LICENSE' for p in packages if p['name'] == 'cssparser')
for package in packages:
    if package['source']:
        source = f"https://crates.io/api/v1/crates/{package['name']}/{package['version']}/download"
        collect(package, Path(package['manifest_path']).parent, source)

print('Dependency licenses, including build tools. Source packages are linked below.')
print('Eclipse Layout Kernel for JavaScript (EPL-2.0) source https://github.com/kieler/elkjs')
for text, labels in sorted(texts.items()):
    print('\n' + '-' * 72, *sorted(labels), '', text, sep='\n')
