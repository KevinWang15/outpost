"""Release gates for clean CI runners. Refuse to exercise an occupied real port."""

import http.server
import json
import os
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
from pathlib import Path


def wait_for(check, seconds=180):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            if check():
                return
        except OSError:
            pass
        time.sleep(0.25)
    raise RuntimeError(f'Timed out waiting for {check}')


def get(path, timeout=5):
    with urllib.request.urlopen('http://127.0.0.1:6620' + path, timeout=timeout) as response:
        return response.read()


def healthy():
    return json.loads(get('/api/auth/session')) == {'mode': 'local', 'user': None}


def free():
    with socket.socket() as sock:
        return sock.connect_ex(('127.0.0.1', 6620)) != 0


def probe_existing(binary, env):
    class Handler(http.server.BaseHTTPRequestHandler):
        mode = 'hosted'

        def do_GET(self):
            assert self.path == '/api/auth/session'
            self.send_response(200)
            self.end_headers()
            self.wfile.write(json.dumps({'mode': self.mode, 'user': None}).encode())

    class Server(http.server.ThreadingHTTPServer):
        allow_reuse_address = True

    with Server(('127.0.0.1', 6620), Handler) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            args = [binary, '--ensure-server']
            assert subprocess.run(args, env=env, timeout=15).returncode != 0
            Handler.mode = 'local'
            subprocess.run(args, env=env, check=True, timeout=15)
        finally:
            server.shutdown()
            thread.join()


def stop(process):
    if process.poll() is None:
        process.terminate()
        process.wait(timeout=15)


def desktop(binary, env):
    marker = Path(env['OUTPOST_DESKTOP_DATA_DIR']) / 'desktop-instance.json'
    marker.unlink(missing_ok=True)
    process = subprocess.Popen([binary], env=env, stdin=subprocess.DEVNULL)
    try:
        wait_for(lambda: marker.exists() and process.poll() is None)
    except BaseException:
        stop(process)
        raise
    return process


def mac(binary, standalone, env):
    single = desktop(standalone, env)
    try:
        assert free(), 'Standalone Desktop started a listener'
    finally:
        stop(single)
    probe_existing(binary, env)
    app = desktop(binary, env)
    try:
        wait_for(healthy)
        assert b'<html' in get('/').lower()

        def listener():
            return int(subprocess.check_output(['lsof', '-nP', '-tiTCP:6620', '-sTCP:LISTEN']))

        pid = listener()
        assert '/.outpost/all-in-one/' in subprocess.check_output(
            ['lsof', '-a', '-p', str(pid), '-d', 'cwd'], text=True
        )
        stop(app)
        assert healthy() and listener() == pid
        again = desktop(binary, env)
        try:
            assert healthy() and listener() == pid
        finally:
            stop(again)
        os.kill(pid, signal.SIGTERM)
        wait_for(free)
    finally:
        stop(app)


def runtime(resources, env):
    args = ['/bin/sh', resources / 'start-server.sh', resources]
    procs = [subprocess.Popen(args, env=env, start_new_session=True) for _ in range(2)]
    try:
        wait_for(healthy)
        assert b'<html' in get('/').lower()
        assert sorted(p.poll() for p in procs if p.poll() is not None) == [75]
        print('Concurrent starts produced a single healthy local server')
    finally:
        for proc in procs:
            if proc.poll() is None:
                os.killpg(proc.pid, signal.SIGTERM)
                proc.wait(timeout=15)


def stop_home_processes(home):
    """Stop what still runs as the test account, such as the machine service the server set up.

    It outlives the server on purpose, as it does for users, and would otherwise keep
    writing into the home while it is removed.
    """
    if not sys.platform.startswith('linux'):
        return
    marker = ('HOME=' + home).encode()

    def strays():
        found = []
        for entry in os.listdir('/proc'):
            if not entry.isdigit() or int(entry) == os.getpid():
                continue
            try:
                if marker in Path('/proc', entry, 'environ').read_bytes().split(b'\0'):
                    found.append(int(entry))
            except OSError:
                pass
        return found

    for sig in (signal.SIGTERM, signal.SIGKILL):
        for pid in strays():
            try:
                os.kill(pid, sig)
            except ProcessLookupError:
                pass
        deadline = time.monotonic() + 10
        while strays() and time.monotonic() < deadline:
            time.sleep(0.2)
        if not strays():
            return


def installed(binary, env):
    if os.name == 'nt':
        # Reproduce a PowerShell 7 caller whose module path contains only its own modules.
        env = {**env, 'PSMODULEPATH': str(Path(env['PROGRAMFILES']) / 'PowerShell/7/Modules')}
    probe_existing(binary, env)
    args = [binary, '--ensure-server']
    launch = subprocess.run(
        args, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=240
    )
    if launch.returncode:
        print(launch.stdout.decode(errors='replace'), file=sys.stderr)
        if os.name == 'nt':
            log = Path(env['LOCALAPPDATA']) / 'Outpost All-in-One/server-startup.log'
            if log.exists():
                print(log.read_text(errors='replace')[-8000:], file=sys.stderr)
        launch.check_returncode()
    assert healthy() and b'<html' in get('/').lower()
    if os.name == 'nt':
        # The test's process-inspection commands run in Windows PowerShell 5.1.
        inspector_env = os.environ.copy()
        inspector_env.pop('PSMODULEPATH', None)

        def listener():
            return int(
                subprocess.check_output(
                    [
                        'powershell',
                        '-NoProfile',
                        '-Command',
                        '(Get-NetTCPConnection -State Listen -LocalPort 6620).OwningProcess',
                    ],
                    env=inspector_env,
                )
            )
    else:

        def listener():
            cmd = ['lsof', '-nP', '-tiTCP:6620', '-sTCP:LISTEN'] if sys.platform == 'darwin' else ['fuser', '6620/tcp']
            return int(subprocess.check_output(cmd, stderr=subprocess.DEVNULL))

    pid = listener()
    try:
        targets = json.loads(get('/api/targets'))
        assert len(targets) == 1 and targets[0]['kind'] == 'local'
        base = '/api/targets/' + targets[0]['id']

        def ready():
            job = json.loads(get(base + '/installations'))['installation']
            if job and job['status'] == 'failed':
                raise RuntimeError(job.get('error') or 'Local machine setup failed')
            return job and job['status'] == 'succeeded'

        wait_for(ready)
        report = json.loads(get(base + '/software', timeout=60))
        assert any(item['id'] == 'outpost-terminal' and item['status'] == 'installed' for item in report['software'])
        subprocess.run(args, env=env, check=True, timeout=20)
        assert healthy() and listener() == pid
        print(f'Verified native startup, automatic machine service setup and server reuse (PID {pid})')
    finally:
        # The launcher detached the supervisor and server into their own process group.
        if os.name == 'nt':
            supervisor = subprocess.check_output(
                [
                    'powershell',
                    '-NoProfile',
                    '-Command',
                    f"(Get-CimInstance Win32_Process -Filter 'ProcessId={pid}').ParentProcessId",
                ],
                env=inspector_env,
                text=True,
            ).strip()
            subprocess.run(['taskkill', '/PID', supervisor, '/T', '/F'], check=True)
        else:
            group = os.getpgid(pid)
            assert group != os.getpgrp()
            os.killpg(group, signal.SIGTERM)
        wait_for(free)


if __name__ == '__main__':
    if not free():
        raise SystemExit('Port 6620 must be free on the smoke-test runner.')
    mode, *paths = sys.argv[1:]
    if mode == 'installed':
        if (Path.home() / '.outpost' / 'workspace.json').exists():
            raise SystemExit('Installed-package tests require a fresh user workspace.')
        installed(Path(paths[0]).resolve(), os.environ.copy())
        sys.exit(0)
    with tempfile.TemporaryDirectory() as home:
        env = {**os.environ, 'HOME': home, 'OUTPOST_DESKTOP_DATA_DIR': str(Path(home) / 'desktop')}
        if os.name != 'nt':
            env['PATH'] = '/usr/bin:/bin:/usr/sbin:/sbin'
        try:
            {'runtime': runtime, 'mac': mac}[mode](*(Path(p).resolve() for p in paths), env)
        finally:
            stop_home_processes(home)
