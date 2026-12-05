"""Release gates for clean CI runners. Refuse to exercise an occupied real port."""

import http.server
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request


def wait_for(check, seconds=180):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            if check():
                return
        except OSError:
            pass
        time.sleep(0.25)
    raise RuntimeError(f"Timed out waiting for {check}")


def get(path):
    with urllib.request.urlopen("http://127.0.0.1:6620" + path, timeout=2) as response:
        return response.read()


def healthy():
    return json.loads(get("/api/auth/session")) == {"mode": "local", "user": None}


def free():
    with socket.socket() as sock:
        return sock.connect_ex(("127.0.0.1", 6620)) != 0


def probe_existing(binary, env):
    class Handler(http.server.BaseHTTPRequestHandler):
        mode = "hosted"

        def do_GET(self):
            assert self.path == "/api/auth/session"
            self.send_response(200)
            self.end_headers()
            self.wfile.write(json.dumps({"mode": self.mode, "user": None}).encode())

    class Server(http.server.ThreadingHTTPServer):
        allow_reuse_address = True

    with Server(("127.0.0.1", 6620), Handler) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            args = [binary, "--ensure-server"]
            assert subprocess.run(args, env=env, timeout=15).returncode != 0
            Handler.mode = "local"
            subprocess.run(args, env=env, check=True, timeout=15)
        finally:
            server.shutdown()
            thread.join()


def stop(process):
    if process.poll() is None:
        process.terminate()
        process.wait(timeout=15)


def desktop(binary, env):
    marker = Path(env["OUTPOST_DESKTOP_DATA_DIR"]) / "desktop-instance.json"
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
        assert free(), "Standalone Desktop started a listener"
    finally:
        stop(single)
    probe_existing(binary, env)
    app = desktop(binary, env)
    try:
        assert healthy()
        assert b"<html" in get("/").lower()

        def listener():
            return int(subprocess.check_output(["lsof", "-nP", "-tiTCP:6620", "-sTCP:LISTEN"]))

        pid = listener()
        assert "/.outpost/all-in-one/" in subprocess.check_output(["lsof", "-a", "-p", str(pid), "-d", "cwd"], text=True)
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
    args = ["/bin/sh", resources / "start-server.sh", resources]
    procs = [subprocess.Popen(args, env=env, start_new_session=True) for _ in range(2)]
    try:
        wait_for(healthy)
        assert b"<html" in get("/").lower()
        assert sorted(p.poll() for p in procs if p.poll() is not None) == [75]
        print("Concurrent starts produced a single healthy local server")
    finally:
        for proc in procs:
            if proc.poll() is None:
                os.killpg(proc.pid, signal.SIGTERM)
                proc.wait(timeout=15)


def wsl_runtime(resources, env):
    process = subprocess.Popen(["wsl.exe", "--cd", resources, "--exec", "/bin/sh", "-x", "./start-server.sh", "."])
    def ready():
        if process.poll() is not None:
            raise RuntimeError(f"WSL runtime exited with {process.returncode}")
        return healthy()
    wait_for(ready)
    assert b"<html" in get("/").lower()
    print("Verified WSL runtime startup and web UI")


def windows(binary, env):
    resources = binary.parent / "resources/local-server"
    assert (resources / "runtime.tar.gz").stat().st_size > 0
    assert len((resources / "runtime.sha256").read_text().strip()) == 64
    probe_existing(binary, env)
    args = [binary, "--ensure-server"]
    print("Starting the installed bundled server", flush=True)
    with tempfile.TemporaryFile() as output:
        start = subprocess.run(args, env=env, timeout=240, stdout=output, stderr=subprocess.STDOUT)
        if start.returncode:
            output.seek(0)
            print(output.read().decode(errors="replace"), flush=True)
            log = Path(os.environ["LOCALAPPDATA"]) / "Outpost All-in-One/server-startup.log"
            if log.is_file():
                print(log.read_bytes()[-4096:].decode(errors="replace").replace("\x00", ""), flush=True)
            start.check_returncode()
    assert healthy() and b"<html" in get("/").lower()
    # Locate the bundled Node process executing the server, including under WSL 1.
    def listener():
        script = (
            'for f in /proc/[0-9]*/cmdline; do '
            'case "$(tr "\\000" " " < "$f" 2>/dev/null)" in '
            '"./node dist/server/server.js "*) p=${f#/proc/}; echo "${p%/cmdline}";; esac; done'
        )
        return int(subprocess.check_output(["wsl.exe", "--exec", "/bin/sh", "-s"], input=script.encode(), timeout=15))
    pid = listener()
    subprocess.run(args, env=env, check=True, timeout=15)
    assert healthy() and listener() == pid
    print(f"Verified Windows to WSL startup, background persistence and reuse of PID {pid}")



if __name__ == "__main__":
    if not free():
        raise SystemExit("Port 6620 must be free on the smoke-test runner.")
    mode, *paths = sys.argv[1:]
    with tempfile.TemporaryDirectory() as home:
        env = {**os.environ, "HOME": home, "OUTPOST_DESKTOP_DATA_DIR": str(Path(home) / "desktop")}
        if os.name != "nt":
            env["PATH"] = "/usr/bin:/bin:/usr/sbin:/sbin"
        {"runtime": runtime, "mac": mac, "windows": windows, "wsl-runtime": wsl_runtime}[mode](*(Path(p).resolve() for p in paths), env)
