"""Prepare a Developer ID submission, or finish the same submission after Apple accepts it."""

import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

scripts = Path(__file__).resolve().parent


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


def sign(path, disk_image=False):
    # Pure Rust binaries require Hardened Runtime only — zero JIT entitlements needed.
    options = [] if disk_image else ['--options', 'runtime']
    run('codesign', '--force', '--timestamp', '--sign', os.environ['MAC_SIGN_IDENTITY'], *options, path)
    run('codesign', '--verify', '--strict', path)


def sign_all_in_one_resources(resources):
    server = resources / 'outpost-server'
    machine = resources / 'machine-assets'
    if not server.is_file() or not machine.is_dir():
        raise ValueError('All-in-One bundle is missing outpost-server or machine-assets')
    subprocess.run(['shasum', '-a', '256', '-c', 'SHA256SUMS'], cwd=machine, check=True)
    hashes = set()
    sign(server)
    hashes.update(signature_hashes(server))
    signed_machine = set()
    for name in ('outpost-terminal-darwin-arm64', 'outpost-terminal-darwin-x64'):
        binary = machine / name
        if not binary.is_file():
            raise ValueError(f'Missing macOS machine binary: {name}')
        sign(binary)
        hashes.update(signature_hashes(binary))
        signed_machine.add(name)
    manifest = machine / 'SHA256SUMS'
    rows = []
    for line in manifest.read_text().splitlines():
        digest, name = line.split('  ')
        rows.append(f'{sha256(machine / name) if name in signed_machine else digest}  {name}\n')
    manifest.write_text(''.join(rows))
    return hashes


def prepare(source, dest, product, work):
    app_dir = work / 'application'
    run('ditto', '-x', '-k', source, app_dir)
    app = app_dir / 'Outpost.app'
    resources = app / 'Contents/Resources'
    is_all_in_one = (resources / 'outpost-server').is_file()
    if is_all_in_one != (product == 'all-in-one'):
        raise ValueError('The artifact does not match the requested Outpost edition')
    hashes = sign_all_in_one_resources(resources) if is_all_in_one else set()
    sign(app)
    hashes.update(signature_hashes(app, app / 'Contents/MacOS/Outpost'))
    dmg = dest / source.with_suffix('.dmg').name
    run('node', scripts / 'mac-disk-image.mjs', app, dmg, 'bundle' if is_all_in_one else 'desktop')
    sign(dmg, disk_image=True)
    info = subprocess.check_output(['codesign', '-dvvv', dmg], stderr=subprocess.STDOUT, text=True)
    hashes.add(re.search(r'^CDHash=([a-f0-9]+)$', info, re.M)[1])
    receipt = {
        'image': dmg.name,
        'image_sha256': sha256(dmg),
        'submission_sha256': sha256(dmg),
        'cdhashes': sorted(hashes),
    }
    receipt['id'] = notary('submit', dmg, '--no-wait')['id']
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
    if (app / 'Contents/Resources/outpost-server').is_file():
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
