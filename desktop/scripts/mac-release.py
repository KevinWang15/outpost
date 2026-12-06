"""Prepare a Developer ID submission, or finish the same submission after Apple accepts it."""

import hashlib
import json
import os
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

scripts = Path(__file__).resolve().parent
mach_magic = {
    bytes.fromhex(s)
    for s in ('feedface', 'feedfacf', 'cefaedfe', 'cffaedfe', 'cafebabe', 'cafebabf', 'bebafeca', 'bfbafeca')
}


def run(*args):
    subprocess.run(args, check=True)


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def sha256(path):
    with path.open('rb') as f:
        digest = hashlib.sha256()
        for block in iter(lambda: f.read(1024 * 1024), b''):
            digest.update(block)
        return digest.hexdigest()


def notary(operation, *args):
    return json.loads(
        output(
            'xcrun',
            'notarytool',
            operation,
            *args,
            '--keychain-profile',
            os.environ['NOTARY_PROFILE'],
            '--keychain',
            os.environ['NOTARY_KEYCHAIN'],
            '--output-format',
            'json',
        )
    )


def signature_hashes(path, executable=None):
    hashes = set()
    for arch in output('lipo', '-archs', executable or path).split():
        info = subprocess.check_output(
            ['codesign', '--display', '--verbose=4', '--arch', arch, path], stderr=subprocess.STDOUT, text=True
        )
        hashes.add(re.search(r'^CDHash=([a-f0-9]+)$', info, re.M)[1])
    return hashes


def sign(path, entitlements=None, disk_image=False):
    options = [] if disk_image else ['--options', 'runtime']
    if entitlements:
        options += ['--entitlements', entitlements]
    run('codesign', '--force', '--timestamp', '--sign', os.environ['MAC_SIGN_IDENTITY'], *options, path)
    run('codesign', '--verify', '--strict', path)


def sign_runtime(resources, work):
    archive = resources / 'runtime.tar.gz'
    checksum = resources / 'runtime.sha256'
    if sha256(archive) != checksum.read_text().strip():
        raise ValueError('Bundled runtime failed its integrity check')
    runtime = work / 'runtime'
    runtime.mkdir()
    run('tar', '-xzf', archive, '-C', runtime)
    machine = runtime / 'machine'
    subprocess.run(['shasum', '-a', '256', '-c', 'SHA256SUMS'], cwd=machine, check=True)
    jit = work / 'jit.plist'
    jit.write_bytes(plistlib.dumps({'com.apple.security.cs.allow-jit': True}))
    signed = {}
    for path in sorted(runtime.rglob('*')):
        if path.is_symlink() or not path.is_file():
            continue
        with path.open('rb') as f:
            if f.read(4) not in mach_magic:
                continue
        if 'Mach-O' not in output('file', '-b', path):
            continue
        host = path == runtime / 'node' or (path.parent == machine and path.name.startswith('outpost-terminal-darwin-'))
        sign(path, jit if host else None)
        signed[path] = signature_hashes(path)
    for name in ('node', 'machine/outpost-terminal-darwin-arm64', 'machine/outpost-terminal-darwin-x64'):
        if runtime / name not in signed:
            raise ValueError(f'Missing signed runtime executable: {name}')
    manifest = machine / 'SHA256SUMS'
    rows = []
    for line in manifest.read_text().splitlines():
        digest, name = line.split('  ')
        rows.append(f'{sha256(machine / name) if machine / name in signed else digest}  {name}\n')
    manifest.write_text(''.join(rows))
    subprocess.run(
        ['tar', '-czf', archive, '-C', runtime, '.'], env={**os.environ, 'COPYFILE_DISABLE': '1'}, check=True
    )
    checksum.write_text(sha256(archive) + '\n')
    return signed


def prepare(source, dest, product, work):
    app_dir = work / 'application'
    run('ditto', '-x', '-k', source, app_dir)
    app = app_dir / 'Outpost.app'
    runtime = app / 'Contents/Resources/local-server'
    if runtime.is_dir() != (product == 'all-in-one'):
        raise ValueError('The artifact does not match the requested Outpost edition')
    native = sign_runtime(runtime, work) if runtime.is_dir() else {}
    sign(app)
    hashes = signature_hashes(app, app / 'Contents/MacOS/Outpost')
    dmg = dest / source.with_suffix('.dmg').name
    run('node', scripts / 'mac-disk-image.mjs', app, dmg, 'bundle' if native else 'desktop')
    sign(dmg, disk_image=True)
    info = subprocess.check_output(['codesign', '-dvvv', dmg], stderr=subprocess.STDOUT, text=True)
    hashes.add(re.search(r'^CDHash=([a-f0-9]+)$', info, re.M)[1])
    submission = dmg
    if native:
        # Apple's scanner need not unpack the runtime tarball. Expose those same signed bytes in the submission.
        submission = work / 'Notarize.zip'
        with zipfile.ZipFile(submission, 'w', allowZip64=True) as payload:
            payload.write(dmg, dmg.name)
            for path, values in native.items():
                payload.write(path, path.relative_to(work), compress_type=zipfile.ZIP_DEFLATED, compresslevel=1)
                hashes.update(values)
    receipt = {
        'image': dmg.name,
        'image_sha256': sha256(dmg),
        'submission_sha256': sha256(submission),
        'cdhashes': sorted(hashes),
    }
    receipt['id'] = notary('submit', submission, '--no-wait')['id']
    (dest / 'submission.json').write_text(json.dumps(receipt, indent=2) + '\n')
    print('Submitted to Apple:', receipt['id'], flush=True)


def finish(source, dest, work):
    receipt = json.loads((source / 'submission.json').read_text())
    dmg = dest / receipt['image']
    shutil.copyfile(source / dmg.name, dmg)
    if sha256(dmg) != receipt['image_sha256']:
        raise ValueError('The signed image differs from the submitted build')
    job = receipt['id']
    state = notary('info', job)['status']
    if state == 'In Progress':
        # Re-running this job uses the original submission, including after an unusually long Apple review.
        subprocess.run(
            [
                'xcrun',
                'notarytool',
                'wait',
                job,
                '--timeout',
                '10m',
                '--keychain-profile',
                os.environ['NOTARY_PROFILE'],
                '--keychain',
                os.environ['NOTARY_KEYCHAIN'],
            ],
            check=False,
        )
        state = notary('info', job)['status']
    if state == 'In Progress':
        raise RuntimeError(f'Apple is still processing {job}. Re-run the failed job later to finish this submission.')
    log = notary('log', job)
    if state != 'Accepted' or log['status'] != 'Accepted':
        raise ValueError(f'Apple returned {state} for {job}: {json.dumps(log.get("issues"))}')
    covered = {item.get('cdhash', '').lower() for item in log['ticketContents']}
    if log['sha256'].lower() != receipt['submission_sha256'] or not set(receipt['cdhashes']) <= covered:
        raise ValueError(f'Apple ticket {job} does not cover the complete submission')
    run('xcrun', 'stapler', 'staple', dmg)
    run('xcrun', 'stapler', 'validate', dmg)
    run('codesign', '--verify', '--strict', dmg)
    run('spctl', '--assess', '--type', 'open', '--context', 'context:primary-signature', dmg)
    mount = work / 'mount'
    mount.mkdir()
    run('hdiutil', 'attach', '-readonly', '-nobrowse', '-mountpoint', mount, dmg)
    app = work / 'Outpost.app'
    try:
        run('ditto', mount / 'Outpost.app', app)
    finally:
        run('hdiutil', 'detach', mount)
    run('xcrun', 'stapler', 'staple', app)
    run('xcrun', 'stapler', 'validate', app)
    run('codesign', '--verify', '--strict', '--deep', app)
    run('spctl', '--assess', '--type', 'execute', app)
    run('ditto', '-c', '-k', '--keepParent', app, dmg.with_suffix('.zip'))
    if (app / 'Contents/Resources/local-server').is_dir():
        run('python3', scripts.parent / 'all-in-one/smoke.py', 'installed', app / 'Contents/MacOS/Outpost')


if __name__ == '__main__':
    operation, src, dst, *edition = sys.argv[1:]
    destination = Path(dst).resolve()
    destination.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as directory:
        if operation == 'prepare':
            prepare(Path(src).resolve(), destination, *edition, Path(directory))
        elif operation == 'finish':
            finish(Path(src).resolve(), destination, Path(directory))
        else:
            sys.exit('Expected prepare or finish')
