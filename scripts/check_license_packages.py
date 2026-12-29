#!/usr/bin/env python3
"""Check license content in built wheels, source packages and portable archives."""
import argparse
from email.parser import BytesParser
from pathlib import Path
import re
import tarfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]
ASSETS = ROOT / 'crates/guac-bridge/assets'
# Use decimal MB to leave headroom under PyPI's default 100 MiB file limit.
PYPI_MAX_BYTES = 100_000_000
# Maturin adds these alongside the Linux desktop executables. Keep in sync
# with licensing/linux-wheel-notices.txt if the build image or backend changes.
LINUX_LIBRARIES = {
    'libXau', 'libXdmcp', 'libxcb', 'libxcb-xkb', 'libxkbcommon', 'libxkbcommon-x11',
}
EXPECTED = {
    'LICENSE': (ROOT / 'LICENSE').read_bytes(),
    'THIRD-PARTY-NOTICES.txt': (ASSETS / 'THIRD-PARTY-NOTICES.txt').read_bytes(),
}


def check_wheel(archive, path, helpers):
    names = archive.namelist()
    for name in names:
        if name.startswith('guac_bridge.libs/') and not name.endswith('/'):
            library = re.sub(r'(?:-[0-9a-f]+)?\.so(?:\.\d+)*$', '', Path(name).name)
            if library not in LINUX_LIBRARIES:
                raise ValueError(f'{path.name}: review license notices for {name}')
    extension = '.exe' if path.name.endswith('-win_amd64.whl') else ''
    for command in ('guac-bridge', 'guac-bridge-ui'):
        executable = command + extension
        scripts = [name for name in names if name.endswith('.data/scripts/' + executable)]
        if len(scripts) != 1:
            raise ValueError(f'{path.name}: expected one {executable} command')
        # Maturin uses Python launchers for auditwheel-repaired Linux binaries.
        real = 'guac_bridge.scripts/' + executable
        native = real if real in names else scripts[0]
        binary = archive.read(native)
        if binary.startswith(b'#!'):
            raise ValueError(f'{path.name}: missing native {executable}')
        for helper in helpers:
            copies = binary.count(helper.read_bytes())
            expected = 1 if command == 'guac-bridge' else 0
            if copies != expected:
                raise ValueError(f'{path.name}: {executable} contains {copies} copies of '
                                 f'{helper.name}, expected {expected}')
        print(f'{executable}: {archive.getinfo(native).compress_size:,} compressed bytes')
    if any(Path(name).name.startswith('guac-bridge-agent') for name in names):
        raise ValueError(f'{path.name}: duplicate helper payload')


def check(path, helpers=()):
    if path.suffix == '.whl' or path.name.startswith('guac_bridge-') and path.name.endswith('.tar.gz'):
        size = path.stat().st_size
        print(f'{path.name}: {size:,} bytes (budget {PYPI_MAX_BYTES:,})')
        if size > PYPI_MAX_BYTES:
            raise ValueError(f'{path.name}: exceeds the PyPI file budget')
    if zipfile.is_zipfile(path):
        with zipfile.ZipFile(path) as archive:
            if path.suffix == '.whl':
                check_wheel(archive, path, helpers)
            files = {name: archive.read(name) for name in archive.namelist()
                     if Path(name).name in EXPECTED or name.endswith('.dist-info/METADATA')}
    else:
        with tarfile.open(path) as archive:
            files = {member.name: archive.extractfile(member).read() for member in archive.getmembers()
                     if member.isfile() and Path(member.name).name in EXPECTED}
    for basename, content in EXPECTED.items():
        matches = [data for name, data in files.items() if Path(name).name == basename]
        if not matches or any(data != content for data in matches):
            raise ValueError(f'{path.name}: missing or incorrect {basename}')
    if path.suffix == '.whl':
        metadata = [data for name, data in files.items() if name.endswith('.dist-info/METADATA')]
        if len(metadata) != 1:
            raise ValueError(f'{path.name}: expected one package metadata file')
        headers = BytesParser().parsebytes(metadata[0])
        if headers['License-Expression'] != 'MIT':
            raise ValueError(f'{path.name}: project license metadata is not MIT')
        declared = {Path(name).name for name in headers.get_all('License-File', [])}
        if not EXPECTED.keys() <= declared:
            raise ValueError(f'{path.name}: both license files must be declared in wheel metadata')
    print(f'{path.name}: MIT license and full third-party notices verified')


def check_helper(path):
    binary = path.read_bytes()
    compressed = (ASSETS / 'THIRD-PARTY-NOTICES.txt.gz').read_bytes()
    if compressed in binary or b'THIRD-PARTY SOFTWARE NOTICES' in binary:
        raise ValueError(f'{path.name}: helper must exclude the embedded license report')
    print(f'{path.name}: helper excludes the embedded license report')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('archives', nargs='*')
    parser.add_argument('--helper', action='append', type=Path, default=[])
    parser.add_argument('--staged-helpers', action='store_true',
                        help='Verify each staged helper is embedded only once, in the wheel CLI')
    args = parser.parse_args()
    for helper in args.helper:
        check_helper(helper)
    paths = []
    for arg in args.archives:
        path = Path(arg)
        if path.is_dir():
            paths.extend(p for p in path.iterdir() if p.name.endswith(('.whl', '.tar.gz', '.zip', '.crate')))
        else:
            paths.append(path)
    if not paths and not args.helper:
        raise SystemExit('No distribution archives to check')
    helpers = [ASSETS / 'guac-bridge-agent-linux-x86_64',
               ASSETS / 'guac-bridge-agent-windows-x86_64.exe'] if args.staged_helpers else []
    for path in sorted(paths):
        check(path, helpers)


if __name__ == '__main__':
    main()
