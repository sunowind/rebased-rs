"""Collect notices from the locked dependency trees for the macOS bundle."""
import json
from pathlib import Path
import subprocess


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
texts = {}


def collect(package, directory, source):
    name = package['name']
    paths = sorted(p for p in directory.iterdir() if p.is_file() and
                   p.name.lower().startswith(('license', 'licence', 'copying', 'notice')))
    if not paths:
        repo = package.get('repository', '').removeprefix('https://github.com/')
        if repo == 'servo/stylo' and package['license'] == 'MPL-2.0':
            paths = [mpl]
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


frontend(output('pnpm', '--dir', 'web', 'list', '--prod', '--depth', 'Infinity', '--json')[0])
packages = output('cargo', 'metadata', '--locked', '--format-version', '1',
                  '--filter-platform', 'aarch64-apple-darwin')['packages']
mpl = next(Path(p['manifest_path']).parent / 'LICENSE' for p in packages if p['name'] == 'cssparser')
for package in packages:
    if package['source']:
        source = f"https://crates.io/api/v1/crates/{package['name']}/{package['version']}/download"
        collect(package, Path(package['manifest_path']).parent, source)

print('Dependency licenses, including build tools. Source packages are linked below.')
print('Eclipse Layout Kernel for JavaScript (EPL-2.0) source https://github.com/kieler/elkjs')
for text, labels in sorted(texts.items()):
    print('\n' + '-' * 72, *sorted(labels), '', text, sep='\n')
