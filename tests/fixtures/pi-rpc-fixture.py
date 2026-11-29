#!/usr/bin/env python3
"""Pi's RPC mode (`pi --mode rpc --session-id ID`), scripted: it answers prompts
with streamed text, keeps the session in Pi's file layout, and lists models."""

import json
import os
import subprocess
import sys
import time
import uuid
from datetime import datetime, timezone
from pathlib import Path

arguments = sys.argv[1:]
session_id = arguments[arguments.index('--session-id') + 1]
cwd = os.getcwd()
store = Path(os.environ.get('PI_CODING_AGENT_DIR', str(Path.home() / '.pi' / 'agent'))) / 'sessions'
folder = store / ('--' + cwd.strip('/').replace('/', '-') + '--')
existing = next(iter(folder.glob('*_' + session_id + '.jsonl')), None) if folder.exists() else None
path = existing or folder / (
    datetime.now(timezone.utc).strftime('%Y-%m-%dT%H-%M-%S-000Z') + '_' + session_id + '.jsonl'
)
model = {'provider': 'fixture', 'id': 'fixture-fast', 'name': 'Fixture Fast'}
messages = []
if existing:
    for line in existing.read_text().splitlines():
        record = json.loads(line)
        if record.get('type') == 'message':
            messages.append(record['message'])


def send(record):
    sys.stdout.write(json.dumps(record) + '\n')
    sys.stdout.flush()


def append(message):
    messages.append(message)
    if not path.exists():
        folder.mkdir(parents=True, exist_ok=True)
        header = {
            'type': 'session',
            'version': 3,
            'id': session_id,
            'timestamp': datetime.now(timezone.utc).isoformat(),
            'cwd': cwd,
        }
        path.write_text(json.dumps(header) + '\n')
    with path.open('a') as stream:
        entry = {'type': 'message', 'id': uuid.uuid4().hex[:8], 'timestamp': datetime.now(timezone.utc).isoformat()}
        stream.write(json.dumps({**entry, 'message': message}) + '\n')


def mcp_call(tool):
    """Call Outpost's MCP server as Pi's extension registered it."""
    server = json.loads(os.environ.get('OUTPOST_PI_MCP', '{}')).get('outpost')
    if not server:
        return 'no Outpost server'
    process = subprocess.Popen(
        [server['command'], *server['args']],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        env={**os.environ, **server.get('env', {})},
        text=True,
    )
    requests = [
        {'jsonrpc': '2.0', 'id': 1, 'method': 'initialize', 'params': {'protocolVersion': '2025-06-18'}},
        {'jsonrpc': '2.0', 'id': 2, 'method': 'tools/call', 'params': {'name': tool, 'arguments': {}}},
    ]
    output, _ = process.communicate('\n'.join(json.dumps(item) for item in requests) + '\n', timeout=60)
    return [json.loads(line) for line in output.splitlines() if line.strip()][-1]['result']['content'][0]['text']


def prompt(command):
    text = command.get('message', '')
    send(
        {
            'id': command.get('id'),
            'type': 'response',
            'command': 'prompt',
            'success': True,
            'data': {'disposition': 'started'},
        }
    )
    send({'type': 'agent_start'})
    append({'role': 'user', 'content': text, 'timestamp': int(time.time() * 1000)})
    reply = 'Fixture reply to: ' + text
    if text.startswith('list sessions'):
        reply = mcp_call('list_sessions')
    if command.get('images'):
        reply += ' (' + str(len(command['images'])) + ' image)'
    send({'type': 'message_start', 'message': {'role': 'assistant', 'content': [], 'stopReason': 'pending'}})
    if 'tool' in text:
        send({'type': 'tool_execution_start', 'toolCallId': 'call-1', 'toolName': 'bash', 'args': {'command': 'true'}})
        send(
            {
                'type': 'tool_execution_end',
                'toolCallId': 'call-1',
                'toolName': 'bash',
                'result': {'content': [{'type': 'text', 'text': 'ok'}]},
                'isError': False,
            }
        )
    middle = len(reply) // 2
    for part in (reply[:middle], reply[middle:]):
        send(
            {
                'type': 'message_update',
                'assistantMessageEvent': {'type': 'text_delta', 'contentIndex': 0, 'delta': part},
            }
        )
    answer = {'role': 'assistant', 'content': [{'type': 'text', 'text': reply}], 'stopReason': 'stop'}
    append(answer)
    send({'type': 'message_end', 'message': answer})
    send({'type': 'agent_end', 'messages': [answer]})
    send({'type': 'agent_settled', 'aborted': False})


Path(cwd, 'pi-rpc-args.json').write_text(json.dumps(arguments))
for line in sys.stdin:
    if not line.strip():
        continue
    command = json.loads(line)
    kind = command.get('type')
    respond = {'id': command.get('id'), 'type': 'response', 'command': kind, 'success': True}
    if kind == 'prompt':
        prompt(command)
    elif kind == 'get_available_models':
        send(
            {
                **respond,
                'data': {'models': [model, {'provider': 'fixture', 'id': 'fixture-deep', 'name': 'Fixture Deep'}]},
            }
        )
    elif kind == 'get_state':
        send(
            {
                **respond,
                'data': {'model': model, 'sessionId': session_id, 'sessionFile': str(path), 'isStreaming': False},
            }
        )
    elif kind == 'get_messages':
        send({**respond, 'data': {'messages': messages}})
    elif kind == 'set_model':
        model = {'provider': command['provider'], 'id': command['modelId'], 'name': command['modelId']}
        send({**respond, 'data': model})
    elif kind == 'abort':
        send(respond)
    else:
        send({**respond, 'success': False, 'error': 'Unknown command: ' + str(kind)})
