"""Build an offline per-user installer from the staged Ubuntu package."""

import hashlib
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

package, output = (Path(arg).resolve() for arg in sys.argv[1:])
desktop = Path(__file__).resolve().parents[1]


def command(*args):
    return subprocess.check_output(args, text=True).strip()


def sha256(path):
    digest = hashlib.sha256()
    with path.open('rb') as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(block)
    return digest.hexdigest()


def package_name(path):
    path = str(path)
    for candidate in (path, path.removeprefix('/usr') if path.startswith('/usr/') else '/usr' + path):
        result = subprocess.run(['dpkg-query', '-S', candidate], capture_output=True, text=True)
        if result.returncode == 0:
            return result.stdout.splitlines()[0].split(':')[0]
    raise RuntimeError(f'Cannot identify Ubuntu package for {path}')


with tempfile.TemporaryDirectory() as temporary:
    work = Path(temporary)
    usr = package / 'usr'
    app = work / 'Outpost'
    shutil.copytree(usr / 'lib/outpost', app)
    shutil.copy2(usr / 'share/applications/outpost.desktop', app)
    shutil.copy2(usr / 'share/icons/hicolor/256x256/apps/outpost.png', app / 'outpost.png')
    private = app / 'Resources/linux-desktop'
    helpers, libraries = private / 'bin', private / 'lib'
    helpers.mkdir(parents=True)
    libraries.mkdir()
    arch = command('dpkg', '--print-architecture')
    machine, triplet = {'amd64': ('x86_64', 'x86_64-linux-gnu'), 'arm64': ('aarch64', 'aarch64-linux-gnu')}[arch]
    owners = set()
    executables = [app / 'bin/Outpost']
    server_bin = app / 'Resources/outpost-server'
    if server_bin.is_file():
        executables.append(server_bin)
    # Native Rust x11rb clipboard spawns Xvfb directly and writes .Xauthority itself — only Xvfb is needed.
    xvfb = Path('/usr/bin/Xvfb')
    shutil.copy2(xvfb, helpers / 'Xvfb')
    owners.add(package_name(xvfb))
    executables.append(helpers / 'Xvfb')
    # Prefer the host's desktop stack. Ship the missing libraries privately and leave libc to Ubuntu.
    sources = {}
    for exe in executables:
        for line in command('ldd', exe).splitlines():
            if 'not found' in line:
                raise RuntimeError(f'{exe.name}: {line.strip()}')
            match = re.match(r'\s*(\S+) => (/\S+) \(', line)
            if match:
                sources[match[1]] = Path(match[2]).resolve()
    for soname, source in sources.items():
        owner = package_name(source)
        if owner == 'libc6':
            continue
        shutil.copy2(source, libraries / soname)
        owners.add(owner)
    for exe in executables:
        if exe.parent == helpers:
            sibling = '../lib'
        elif exe.parent == app / 'Resources':
            sibling = 'linux-desktop/lib'
        else:
            sibling = '../Resources/linux-desktop/lib'
        command('patchelf', '--force-rpath', '--set-rpath', f'/lib/{triplet}:/usr/lib/{triplet}:$ORIGIN/{sibling}', exe)
    notices = app / 'Resources/licenses/ubuntu'
    notices.mkdir()
    for owner in owners:
        shutil.copy2(Path('/usr/share/doc') / owner / 'copyright', notices / (owner + '.txt'))
    payload = work / 'app.tar.gz'
    command('tar', '-czf', payload, '-C', app, '.')
    script = (desktop / 'packaging/linux-user-install.py').read_text()
    script = script.replace('@PAYLOAD_SHA256@', sha256(payload)).replace('@MACHINE@', machine)
    header = ('#!/bin/sh\nexec python3 - "$0" "$@" <<\'OUTPOST_INSTALLER\'\n' + script + 'OUTPOST_INSTALLER\n').encode()
    # Fixed width keeps both offsets valid after substitution (the installer parses each field as an integer).
    header = header.replace(b'@PAYLOAD_OFFSET@', str(len(header)).encode().rjust(len(b'@PAYLOAD_OFFSET@')))
    output.parent.mkdir(exist_ok=True, parents=True)
    with tempfile.NamedTemporaryFile(dir=output.parent, delete=False) as result:
        partial = Path(result.name)
        try:
            result.write(header)
            with payload.open('rb') as stream:
                shutil.copyfileobj(stream, result)
            result.flush()
            partial.chmod(0o755)
            partial.replace(output)
        finally:
            partial.unlink(missing_ok=True)
