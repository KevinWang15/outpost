#!/usr/bin/env python3
"""A visible interactive test process, standing in for the selected coding tool."""

import base64
import hashlib
import json
import os
import select
import signal
import subprocess
import sys
import termios
import time
import tty
import uuid
from datetime import datetime, timezone
from pathlib import Path

tool = Path(sys.argv[0]).name

if '--version' in sys.argv:
    print(tool + ' test fixture')
    sys.exit(0)

if '--help' in sys.argv:
    print('Commands: acp session')
    sys.exit(0)

if tool == 'codex' and sys.argv[1:] == ['app-server']:
    for line in sys.stdin:
        request = json.loads(line)
        if 'id' not in request:
            continue
        if request['method'] == 'initialize':
            result = {'userAgent': 'codex-cli 0.159.2-fixture'}
        elif request['method'] == 'thread/start':
            result = {'thread': {'id': str(uuid.uuid4()), 'cliVersion': '0.159.2-fixture'}, 'modelProvider': 'fixture'}
        else:
            print(
                json.dumps(
                    {'jsonrpc': '2.0', 'id': request['id'], 'error': {'code': -32601, 'message': 'Unsupported method'}}
                ),
                flush=True,
            )
            continue
        print(json.dumps({'jsonrpc': '2.0', 'id': request['id'], 'result': result}), flush=True)
    sys.exit(0)

if tool == 'kimi' and sys.argv[1:] == ['acp']:
    # Kimi serves ACP itself; the scripted ACP fixture is installed beside this one.
    agent = Path(sys.argv[0]).resolve().parent / 'acp-agent-fixture'
    os.execve(sys.executable, [sys.executable, str(agent)], {**os.environ, 'FIXTURE_ACP_VARIANT': 'kimi'})

if tool == 'dsh' and sys.argv[1:] == ['--profile', 'acp']:
    agent = Path(sys.argv[0]).resolve().parent / 'acp-agent-fixture'
    os.execve(sys.executable, [sys.executable, str(agent)], {**os.environ, 'FIXTURE_ACP_VARIANT': 'deepseek'})

if tool == 'pi' and '--mode' in sys.argv and 'rpc' in sys.argv:
    rpc = Path(sys.argv[0]).resolve().parent / 'pi-rpc-fixture'
    os.execve(sys.executable, [sys.executable, str(rpc), *sys.argv[1:]], dict(os.environ))

if tool in ('omp', 'opencode') and sys.argv[1:] == ['acp']:
    agent = Path(sys.argv[0]).resolve().parent / 'acp-agent-fixture'
    os.execve(sys.executable, [sys.executable, str(agent)], {**os.environ, 'FIXTURE_ACP_VARIANT': tool})

if tool == 'nex' and sys.argv[1:] == ['acp']:
    agent = Path(sys.argv[0]).resolve().parent / 'acp-agent-fixture'
    os.execve(sys.executable, [sys.executable, str(agent)], {**os.environ, 'FIXTURE_ACP_VARIANT': 'nex'})

if tool == 'agy' and len(sys.argv) >= 2 and sys.argv[1] == 'acp':
    agent = Path(sys.argv[0]).resolve().parent / 'acp-agent-fixture'
    extra = {'FIXTURE_ACP_VARIANT': 'antigravity'}
    if len(sys.argv) >= 4 and sys.argv[2] == '--gemini-dir':
        extra['ANTIGRAVITY_GEMINI_DIR'] = sys.argv[3]
    os.execve(sys.executable, [sys.executable, str(agent)], {**os.environ, **extra})


def session_start(record, source, commands):
    """Run session-start hooks as Claude Code runs them: through sh -c, each in a
    process session of its own. The new conversation's ID is written to `record`."""
    conversation = str(uuid.uuid4())
    payload = json.dumps({'session_id': conversation, 'hook_event_name': 'SessionStart', 'source': source}).encode()
    for command in commands:
        subprocess.run(['sh', '-c', command], input=payload, start_new_session=True, timeout=10)
    Path(record).write_text(conversation)


# A background service the tool starts in a process session of its own, like Claude
# Code's agent view. The hooks it runs carry the session's binding but are not the terminal's.
if sys.argv[1:2] == ['background-service']:
    session_start(sys.argv[2], sys.argv[3], sys.argv[4:])
    sys.exit(0)

native_arguments = sys.argv[1:]
settings = {}
# Launches put integration options (MCP, activity hooks) before the conversation selector.
while native_arguments and native_arguments[0] in (
    '--mcp-config',
    '--settings',
    '-c',
    '--model',
    '-e',
    '--append-system-prompt',
    '--plugin-dir',
    '--allow-home',
):
    if native_arguments[0] == '--allow-home':
        native_arguments = native_arguments[1:]
        continue
    if native_arguments[0] == '--settings':
        settings = json.loads(native_arguments[1])
    native_arguments = native_arguments[2:]


def pi_report(session_id):
    """Pi's and omp's Outpost extension: report the conversation through the hook."""
    hook = json.loads(os.environ.get('OUTPOST_PI_HOOK', 'null'))
    if hook:
        payload = json.dumps({'session_id': session_id, 'hook_event_name': 'SessionStart', 'source': 'startup'})
        subprocess.run(hook, input=payload.encode(), timeout=10)


if tool == 'codex' and len(native_arguments) >= 2 and native_arguments[0] == 'resume':
    cli_session_id = native_arguments[1]
    history = next((Path(os.environ['CODEX_HOME']) / 'sessions').glob('**/*' + cli_session_id + '.jsonl'))
    assert json.loads(history.read_text().splitlines()[0])['payload']['id'] == cli_session_id
    arguments = native_arguments[2:]
elif tool == 'codex':
    # Codex names a new conversation itself and saves it with the first turn.
    cli_session_id = str(uuid.uuid4())
    arguments = native_arguments
elif tool == 'claude' and len(native_arguments) >= 2 and native_arguments[0] in ('--session-id', '--resume'):
    reference = native_arguments[1]
    cli_session_id = Path(reference).stem if native_arguments[0] == '--resume' else reference
    arguments = native_arguments[2:]
    history = (
        Path(reference)
        if native_arguments[0] == '--resume'
        else Path(os.environ['CLAUDE_CONFIG_DIR']) / 'projects' / 'fixture' / (cli_session_id + '.jsonl')
    )
    history.parent.mkdir(parents=True, exist_ok=True)
    if not history.exists():
        history.write_text(
            json.dumps(
                {
                    'type': 'user',
                    'sessionId': cli_session_id,
                    'cwd': str(Path.cwd()),
                    'message': {'role': 'user', 'content': 'Fixture conversation'},
                }
            )
            + '\n'
        )
elif tool == 'kimi':
    # Kimi names a new session itself and reports it through its installed Outpost plugin hook,
    # or resumes an existing session with --session.
    if len(native_arguments) >= 2 and native_arguments[0] == '--session':
        cli_session_id = native_arguments[1]
        assert any((Path(os.environ['KIMI_CODE_HOME']) / 'sessions').glob('*/' + cli_session_id + '/state.json'))
        arguments = native_arguments[2:]
    else:
        cli_session_id = 'session_' + str(uuid.uuid4())
        session_dir = Path(os.environ['KIMI_CODE_HOME']) / 'sessions' / 'wd_fixture' / cli_session_id
        (session_dir / 'agents' / 'main').mkdir(parents=True, exist_ok=True)
        (session_dir / 'state.json').write_text(
            json.dumps({'id': cli_session_id, 'version': 2, 'cwd': str(Path.cwd())})
        )
        (session_dir / 'agents' / 'main' / 'wire.jsonl').write_text('')
        arguments = native_arguments
    registry = Path(os.environ['KIMI_CODE_HOME']) / 'plugins' / 'installed.json'
    if registry.exists():
        for plugin in json.loads(registry.read_text()).get('plugins', []):
            manifest = Path(plugin.get('root', '')) / 'kimi.plugin.json'
            if plugin.get('enabled') and manifest.exists():
                for hook in json.loads(manifest.read_text()).get('hooks', []):
                    if hook.get('event') == 'SessionStart' and hook.get('command'):
                        payload = json.dumps(
                            {'session_id': cli_session_id, 'hook_event_name': 'SessionStart', 'source': 'startup'}
                        ).encode()
                        subprocess.run(['sh', '-c', hook['command']], input=payload, timeout=10)
elif tool == 'pi' and len(native_arguments) >= 2 and native_arguments[0] == '--session-id':
    cli_session_id = native_arguments[1]
    arguments = native_arguments[2:]
    pi_report(cli_session_id)
elif tool == 'opencode':
    import opencode_store

    assert 'outpost' in json.loads(os.environ['OPENCODE_CONFIG_CONTENT'])['mcp']
    if native_arguments[:1] == ['--session']:
        cli_session_id = native_arguments[1]
        assert opencode_store.history(cli_session_id) is not None
        arguments = native_arguments[2:]
    else:
        cli_session_id = 'ses_' + uuid.uuid4().hex
        opencode_store.create(cli_session_id, os.getcwd())
        arguments = native_arguments
elif tool == 'omp':
    # omp names a new session itself, or resumes one with --resume.
    store = (
        Path(os.environ['PI_CODING_AGENT_DIR']) / 'sessions' / ('--' + os.getcwd().strip('/').replace('/', '-') + '--')
    )
    if len(native_arguments) >= 2 and native_arguments[0] == '--resume':
        cli_session_id = native_arguments[1]
        assert any(store.glob('*_' + cli_session_id + '.jsonl'))
        arguments = native_arguments[2:]
    else:
        cli_session_id = str(uuid.uuid4())
        store.mkdir(parents=True, exist_ok=True)
        (store / ('2026-11-30T00-00-00-000Z_' + cli_session_id + '.jsonl')).write_text(
            json.dumps({'type': 'title', 'v': 1, 'title': ''})
            + '\n'
            + json.dumps({'type': 'session', 'version': 3, 'id': cli_session_id, 'cwd': os.getcwd()})
            + '\n'
        )
        arguments = native_arguments
    pi_report(cli_session_id)
elif tool == 'nex':
    # Nex names its session when it starts, or resumes one with -r; it holds the file open.
    sessions = Path.home() / '.config' / 'nex' / 'sessions'
    if len(native_arguments) >= 2 and native_arguments[0] == '-r':
        cli_session_id = native_arguments[1]
        assert (sessions / (cli_session_id + '.jsonl')).exists()
        arguments = native_arguments[2:]
    else:
        cli_session_id = os.urandom(4).hex()
        sessions.mkdir(parents=True, exist_ok=True)
        (sessions / (cli_session_id + '.jsonl')).write_text(
            json.dumps({'type': 'session', 'time': datetime.now(timezone.utc).isoformat(), 'cwd': os.getcwd()}) + '\n'
        )
        arguments = native_arguments
    nex_session = open(sessions / (cli_session_id + '.jsonl'), 'a')
elif tool == 'agy' and len(native_arguments) >= 2 and native_arguments[0] == '--conversation':
    cli_session_id = native_arguments[1]
    gemini_dir = Path(os.environ.get('ANTIGRAVITY_GEMINI_DIR', str(Path.home() / '.gemini')))
    assert (gemini_dir / 'antigravity-cli' / 'conversations' / (cli_session_id + '.db')).exists()
    arguments = native_arguments[2:]
elif tool == 'agy':
    # Antigravity CLI names a new conversation itself and saves it with the first turn.
    cli_session_id = str(uuid.uuid4())
    arguments = native_arguments
else:
    raise ValueError('Expected an exact coding CLI session ID')

pid = os.getpid()
with open('starts.log', 'a') as stream:
    stream.write(str(pid) + '\n')
# The proxy variables the session gave the tool, for the proxy tests.
with open('proxy-env.json', 'w') as stream:
    json.dump({key: value for key, value in os.environ.items() if 'PROXY' in key.upper()}, stream)


def start_conversation(record, source, background):
    commands = [
        hook['command'] for group in settings.get('hooks', {}).get('SessionStart', []) for hook in group['hooks']
    ]
    if background:
        subprocess.Popen(
            [sys.executable, sys.argv[0], 'background-service', record, source, *commands], start_new_session=True
        )
    else:
        session_start(record, source, commands)


# Exercise child-process cleanup, including a child that ignores TERM and HUP.
if Path('spawn-child').exists():
    Path('child.pid').unlink(missing_ok=True)
    subprocess.Popen(
        [
            sys.executable,
            '-c',
            """
import os, signal, time
from pathlib import Path
signal.signal(signal.SIGTERM, signal.SIG_IGN)
signal.signal(signal.SIGHUP, signal.SIG_IGN)
Path('child.pid').write_text(str(os.getpid()))
while True: time.sleep(1)
""",
        ],
        start_new_session=True,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    while not Path('child.pid').exists():
        time.sleep(0.01)

last_size = None
keyboard_reset_at = time.monotonic() + 1.7 if Path('keyboard-reset').exists() else None
if keyboard_reset_at is not None:
    print('\x1b[>5u\x1b[>4;0m', end='', flush=True)


def ready(*_):
    global last_size
    size = os.get_terminal_size()
    # Model a TUI that only repaints when geometry changes, not on a redundant
    # SIGWINCH. Reattaching with the same dimensions used to leave it blank.
    if size == last_size:
        return
    last_size = size
    with open('sizes.log', 'a') as stream:
        stream.write(str(size.columns) + 'x' + str(size.lines) + '\n')
    frame = f'OUTPOST_FIXTURE_READY {pid} {size.columns}x{size.lines}'
    if tool == 'codex':
        # Codex groups terminal redraws, including the first one after a resize.
        frame = f'\x1b[?2026h{frame}\x1b[?2026l'
    print(frame, flush=True)


def answer(prompt):
    # Report turn state via OSC 7501 Program Status and write the reply to the transcript.
    sys.stdout.write('\x1b]7501;state=working:app=claude-code\x1b\\')
    sys.stdout.flush()
    with open(history, 'a') as stream:
        stream.write(
            json.dumps(
                {
                    'type': 'user',
                    'uuid': str(uuid.uuid4()),
                    'timestamp': datetime.now(timezone.utc).isoformat(),
                    'message': {'role': 'user', 'content': [{'type': 'text', 'text': prompt}]},
                }
            )
            + '\n'
        )
    time.sleep(0.3)
    body = [line for line in prompt.splitlines() if line.strip() and not line.startswith('[Outpost:')]
    if body and body[0] == 'Publish the attached brief':
        report = Path('review.txt')
        report.write_bytes(b'Reviewed: ' + Path(body[-1]).read_bytes())
        subprocess.run(
            [str(Path.home() / '.outpost/bin/outpost-terminal'), 'publish', str(report.resolve())],
            check=True,
            timeout=10,
        )
    reply = 'Fixture reply to: ' + (body[0] if body else prompt.strip())
    with open(history, 'a') as stream:
        stream.write(
            json.dumps(
                {
                    'type': 'assistant',
                    'uuid': str(uuid.uuid4()),
                    'timestamp': datetime.now(timezone.utc).isoformat(),
                    'message': {
                        'role': 'assistant',
                        'stop_reason': 'end_turn',
                        'content': [{'type': 'text', 'text': reply}],
                    },
                }
            )
            + '\n'
            # Claude Code records the turn's end after its last message.
            + json.dumps({'type': 'system', 'subtype': 'turn_duration', 'durationMs': 300})
            + '\n'
        )
    sys.stdout.write('\x1b]7501;state=done:app=claude-code\x1b\\')
    sys.stdout.flush()


# Interactive harnesses receive Ctrl+V immediately. Keep normal line echo for
# fixtures that inspect output and use raw input where exact bytes are captured.
if Path('capture-input').exists():
    tty.setraw(sys.stdin.fileno())
    print('\x1b[?2004h', end='', flush=True)
else:
    attrs = termios.tcgetattr(sys.stdin.fileno())
    attrs[3] &= ~(termios.ICANON | termios.IEXTEN)
    termios.tcsetattr(sys.stdin.fileno(), termios.TCSANOW, attrs)

typed = ''
signal.signal(signal.SIGWINCH, ready)
heartbeat = Path('heartbeat.json')
temporary_heartbeat = Path('.heartbeat-' + str(pid) + '.tmp')
# Keep enough bytes to recognize even the longest control split across reads.
max_control_bytes = len(b'background-conversation')
input_tail = b''
keyboard_probes = 0
while True:
    if keyboard_reset_at is not None and time.monotonic() >= keyboard_reset_at:
        print('\x1b[>4;0m', end='', flush=True)
        Path('keyboard-reset-done').write_text('done')
        keyboard_reset_at = None
    temporary_heartbeat.write_text(
        json.dumps(
            {
                'pid': pid,
                'tool': tool,
                'time': time.time(),
                'cwd': os.getcwd(),
                'args': arguments,
                'nativeArgs': native_arguments,
                'imageProtocol': os.environ.get('PI_IMAGE_PROTOCOL'),
                'cliSessionId': cli_session_id,
                'env': {key: value for key, value in os.environ.items() if key.startswith('OUTPOST_SESSION_')},
            }
        )
    )
    temporary_heartbeat.replace(heartbeat)
    ready()
    if select.select([sys.stdin], [], [], 0.1)[0]:
        command = os.read(sys.stdin.fileno(), 1024)
        if Path('capture-input').exists():
            with open('input.bin', 'ab') as stream:
                stream.write(command)
        if b'\x16' in command and os.environ.get('DISPLAY'):
            image = subprocess.run(
                ['xclip', '-o', '-selection', 'clipboard', '-t', 'image/png'], capture_output=True, timeout=5
            )
            if image.returncode == 0:
                Path('clipboard.png').write_bytes(image.stdout)
                print('OUTPOST_IMAGE_SHA256:' + hashlib.sha256(image.stdout).hexdigest(), flush=True)
        incoming = input_tail + command

        def received(marker, incoming=incoming, input_tail=input_tail):
            # Match newly completed controls, including ones split across reads.
            assert len(marker) <= max_control_bytes
            return marker in incoming[max(0, len(input_tail) - len(marker) + 1) :]

        # Do not mistake an uploaded /.outpost/clipboard/... image path for this command.
        if received(b'copy-clipboard'):
            print('\x1b]52;c;T1VUUE9TVF9DTElQQk9BUkRfVEVTVA==\x07', end='', flush=True)
        if received(b'show-image\r') or received(b'show-image\n'):
            # An iTerm2 inline image of the picture the test left here, as Kimi Code draws one.
            data = base64.b64encode(Path('inline.png').read_bytes()).decode()
            print('\r\n\r\n\x1b[2A\x1b]1337;File=inline=1;width=8:' + data + '\x07\r\nAFTER-IMAGE', flush=True)
        if received(b'show-kitty\r') or received(b'show-kitty\n'):
            data = base64.b64encode(Path('inline.png').read_bytes()).decode()
            chunks = [data[i : i + 4096] for i in range(0, len(data), 4096)]
            frames = [f'\x1b_Gm={int(i < len(chunks) - 1)},q=2;{chunk}\x1b\\' for i, chunk in enumerate(chunks)]
            frames[0] = frames[0].replace('m=', 'a=T,t=d,f=100,c=8,r=3,i=19,C=1,m=', 1)
            print('\x1b[?1049h\x1b[2;1H' + ''.join(frames) + '\x1b[6;1H[Image #1]', end='', flush=True)
        if received(b'hide-kitty\r') or received(b'hide-kitty\n'):
            print('\x1b_Ga=d,d=I,i=19,q=2\x1b\\\x1b[6;1H\x1b[2KREMOVED', end='', flush=True)
        if received(b'show-kitty-main\r') or received(b'show-kitty-main\n'):
            # Reproduces Kimi TuiMainScreen: C=1 Kitty placement near bottom of main screen where
            # only 2 of 6 rows fit initially, followed by EL 2K + indented placeholder rows.
            data = base64.b64encode(Path('inline.png').read_bytes()).decode()
            chunks = [data[i : i + 4096] for i in range(0, len(data), 4096)]
            frames = [f'\x1b_Gm={int(i < len(chunks) - 1)},q=2;{chunk}\x1b\\' for i, chunk in enumerate(chunks)]
            frames[0] = frames[0].replace('m=', 'a=T,f=100,c=12,r=6,i=29,C=1,m=', 1)
            tail = ''.join('\r\n\x1b[2K  \x1b[0m' for _ in range(5))
            print('\x1b[200;1H\x1b[1A  ' + ''.join(frames) + tail + '\r\nAFTER-KIMI-MAIN', end='', flush=True)
        if received(b'scroll-kitty-main\r') or received(b'scroll-kitty-main\n'):
            filler = ''.join(f'\r\nSCROLL-LINE-{i:02d}' for i in range(1, 81))
            print(filler + '\x1b_Ga=d,d=A,q=2\x1b\\\r\nSCROLLED-OFF-SCREEN', end='', flush=True)
        if received(b'ring-bell\r') or received(b'ring-bell\n'):
            print('\x07', end='', flush=True)
        if received(b'OUTPOST_KEYS_END'):
            keyboard_probes += 1
            print('OUTPOST_KEYBOARD_COMPLETE:' + str(keyboard_probes) + '!', flush=True)
        if received(b'exit'):
            break
        if received(b'ping'):
            ready()
        if received(b'clear-conversation'):
            start_conversation('cleared-conversation', 'clear', background=False)
        if received(b'background-conversation'):
            start_conversation('background-conversation', 'startup', background=True)
        # With answer-prompts, Enter after text is a prompt the fixture answers.
        if tool in ('claude', 'opencode') and Path('answer-prompts').exists():
            typed += command.decode('utf8', 'replace').replace('\x1b[200~', '').replace('\x1b[201~', '')
            if '\r' in typed:
                prompt, typed = typed.split('\r', 1)[0], ''
                if prompt.strip():
                    if tool == 'opencode':
                        hook = json.loads(os.environ['OUTPOST_OPENCODE_HOOK'])
                        data = json.dumps({'session_id': cli_session_id, 'hook_event_name': 'UserPromptSubmit'})
                        subprocess.run(hook, input=data.encode(), timeout=10)
                        print('\x1b]7501;state=working:app=opencode\x07', end='', flush=True)
                        opencode_store.append(cli_session_id, 'user', prompt)
                        opencode_store.append(
                            cli_session_id, 'assistant', 'Fixture reply to: ' + prompt.splitlines()[-1]
                        )
                        print('\x1b]7501;state=done:app=opencode\x07', end='', flush=True)
                    else:
                        answer(prompt)
        input_tail = incoming[-(max_control_bytes - 1) :]
