"""Embedded in the Ubuntu per-user installer; stdin contains this program only."""

import fcntl
import hashlib
import os
import platform
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

digest = '@PAYLOAD_SHA256@'
architecture = '@MACHINE@'
archive = Path(sys.argv[1])
args = sys.argv[2:]
xdg = Path(os.environ.get('XDG_DATA_HOME', ''))
data = xdg if xdg.is_absolute() else Path.home() / '.local/share'
root = data / 'outpost-app'
entry = data / 'applications/outpost.desktop'
marker = 'X-Outpost-User-Install=true'
if args not in ([], ['--uninstall']):
    sys.exit('Usage: sh ' + archive.name + ' [--uninstall]')
if not args and platform.machine() != architecture:
    sys.exit('This installer requires ' + architecture + '. Download the installer for this computer.')

data.mkdir(exist_ok=True, parents=True)
lock = os.open(data, os.O_RDONLY)
fcntl.flock(lock, fcntl.LOCK_EX)
if entry.exists() and marker not in entry.read_text().splitlines():
    sys.exit(f'A custom launcher already exists at {entry}. Move it before installing Outpost.')
ownership = root / '.outpost-user-install'
if root.exists() and not ownership.is_file():
    sys.exit(f'{root} already exists and is not owned by the Outpost installer.')
if args:
    entry.unlink(missing_ok=True)
    if root.exists():
        shutil.rmtree(root)
    print('Removed the per-user Outpost application. Your workspace is in ~/.outpost.')
else:
    root.mkdir(parents=True, exist_ok=True)
    ownership.touch()
    versions = root / 'versions'
    versions.mkdir(exist_ok=True, parents=True)
    version = versions / digest
    with tempfile.TemporaryDirectory(dir=versions) as temporary:
        stage = Path(temporary)
        if not version.is_dir():
            with archive.open('rb') as stream:
                stream.seek(int('@PAYLOAD_OFFSET@'))
                sha = hashlib.sha256()
                for block in iter(lambda: stream.read(1024 * 1024), b''):
                    sha.update(block)
                if sha.hexdigest() != digest:
                    sys.exit('Incomplete or damaged installer. Download the file again.')
                stream.seek(int('@PAYLOAD_OFFSET@'))
                with tarfile.open(fileobj=stream, mode='r|gz') as payload:
                    payload.extractall(stage / 'app', filter='data')
            (stage / 'app').rename(version)
        current = root / 'current'
        (stage / 'current').symlink_to(version.relative_to(root))
        entry.parent.mkdir(exist_ok=True, parents=True)

        # Exec is parsed twice: first as a desktop-entry string, then as command arguments.
        def desktop_string(value):
            return str(value).replace('\\', '\\\\').replace('\n', '\\n').replace('\r', '\\r').replace('\t', '\\t')

        executable = str(current / 'bin/Outpost').replace('%', '%%')
        quoted = ''.join(('\\' + c) if c in '\\"$`' else c for c in executable)
        template = (version / 'outpost.desktop').read_text()
        template = template.replace('Exec=/usr/bin/outpost %u', 'Exec=/usr/bin/env "' + desktop_string(quoted) + '" %u')
        template = template.replace('Icon=outpost\n', 'Icon=' + desktop_string(current / 'outpost.png') + '\n')
        (stage / 'entry').write_text(template + marker + '\n')
        (stage / 'current').replace(current)
        (stage / 'entry').replace(entry)
    print('Installed Outpost. Open it from the applications menu.')
    print('Executable:', current / 'bin/Outpost')

if shutil.which('update-desktop-database') and entry.parent.exists():
    subprocess.run(['update-desktop-database', str(entry.parent)], check=False)
