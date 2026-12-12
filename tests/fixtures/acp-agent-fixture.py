#!/usr/bin/env python3
"""A scripted Agent Client Protocol server standing in for a coding tool's adapter.

It speaks ACP v1 on stdio, keeps conversations in the tool's native store (so
the terminal and Chat continue the same one), and drives Outpost's real MCP
server for session messaging. No model is involved.

Prompt scripts: text containing "permission" asks before its tool call, "wait"
runs until cancelled, "list sessions" and "message <name>: <text>" call the
Outpost MCP tools, "publish NAME" writes NAME and publishes it with
publish_file, and "pass the floor" in a channel prompt mentions the next
member. "slow N" waits N seconds before replying; "crash" exits mid-turn, as a
failing tool would. Other replies echo the prompt without its @-mentions.
"""

import base64
import hashlib
import json
import os
import re
import sqlite3
import subprocess
import sys
import threading
import time
import uuid
from pathlib import Path
from urllib.parse import unquote, urlparse

variant = os.environ.get('FIXTURE_ACP_VARIANT', 'claude')
lock = threading.Lock()
pending = {}
cancelled = threading.Event()
sessions = {}


def send(message):
    with lock:
        sys.stdout.write(json.dumps(message) + '\n')
        sys.stdout.flush()


def notify(session_id, update):
    send({'jsonrpc': '2.0', 'method': 'session/update', 'params': {'sessionId': session_id, 'update': update}})


def request(method, params):
    identifier = 'agent-' + uuid.uuid4().hex
    event = threading.Event()
    pending[identifier] = [event, None]
    send({'jsonrpc': '2.0', 'id': identifier, 'method': method, 'params': params})
    event.wait()
    return pending.pop(identifier)[1]


def antigravity_home():
    return Path(os.environ.get('ANTIGRAVITY_GEMINI_DIR', str(Path.home() / '.gemini'))) / 'antigravity-cli'


def store(session_id):
    if variant == 'antigravity':
        return antigravity_home() / 'brain' / session_id / '.system_generated' / 'logs' / 'transcript_full.jsonl'
    if variant == 'deepseek':
        return Path(os.environ['DSH_HOME']) / 'sessions' / 'fixture' / session_id / 'session.v4.jsonl'
    if variant == 'nex':
        return Path.home() / '.config' / 'nex' / 'sessions' / (session_id + '.jsonl')
    if variant == 'omp':
        folder = Path(os.environ['PI_CODING_AGENT_DIR']) / 'sessions' / 'fixture'
        return folder / ('2026-11-30T00-00-00-000Z_' + session_id + '.jsonl')
    if variant == 'kimi':
        home = Path(os.environ['KIMI_CODE_HOME'])
        return home / 'sessions' / 'fixture' / session_id / 'conversation.jsonl'
    return Path(os.environ['CLAUDE_CONFIG_DIR']) / 'projects' / 'fixture' / (session_id + '.jsonl')


def history(session_id):
    if variant == 'opencode':
        import opencode_store

        return opencode_store.history(session_id)
    path = store(session_id)
    if not path.exists():
        if variant == 'antigravity' and (antigravity_home() / 'conversations' / (session_id + '.db')).exists():
            return []
        return None
    records = []
    for line in path.read_text().splitlines():
        record = json.loads(line)
        if variant == 'antigravity':
            content = record.get('content', '')
            if record.get('type') == 'USER_INPUT':
                match = re.match(r'^<USER_REQUEST>\r?\n([\s\S]*?)\r?\n</USER_REQUEST>', content)
                records.append(('user', match.group(1) if match else content))
            elif record.get('type') == 'PLANNER_RESPONSE' and content:
                records.append(('assistant', content))
            continue
        if variant == 'omp':
            message = record.get('message', {})
            if record.get('type') == 'message' and message.get('role') in ('user', 'assistant'):
                content = message.get('content', '')
                text = content if isinstance(content, str) else ''.join(part.get('text', '') for part in content)
                records.append((message['role'], text))
            continue
        if variant == 'nex':
            message = record.get('msg', {})
            if record.get('type') == 'message' and not message.get('synthetic'):
                records.append((message.get('role'), message.get('content', '')))
            continue
        if variant == 'deepseek':
            kind = {'user/message': 'user', 'assistant/message': 'assistant'}.get(record.get('type'))
            data = record.get('data', {})
            if kind:
                records.append((kind, data.get('message', data).get('content', '')))
            continue
        message = record.get('message')
        if record.get('type') in ('user', 'assistant') and isinstance(message, dict):
            records.append((record['type'], message.get('content', '')))
    return records


def append(session_id, kind, text, cwd):
    if variant == 'opencode':
        import opencode_store

        return opencode_store.append(session_id, kind, text)
    path = store(session_id)
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open('a') as stream:
        record = {'type': kind, 'sessionId': session_id, 'cwd': cwd, 'message': {'role': kind, 'content': text}}
        if variant == 'antigravity':
            wrapped = '<USER_REQUEST>\n' + text + '\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\n</ADDITIONAL_METADATA>'
            record = {
                'step_index': 0,
                'source': 'USER_EXPLICIT' if kind == 'user' else 'MODEL',
                'type': 'USER_INPUT' if kind == 'user' else 'PLANNER_RESPONSE',
                'status': 'DONE',
                'created_at': '2026-11-16T00:00:00Z',
                'content': wrapped if kind == 'user' else text,
            }
        elif variant == 'omp':
            record = {
                'type': 'message',
                'id': uuid.uuid4().hex[:8],
                'timestamp': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime()),
                'message': {'role': kind, 'content': [{'type': 'text', 'text': text}], 'stopReason': 'stop'},
            }
        elif variant == 'nex':
            record = {
                'type': 'message',
                'time': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime()),
                'msg': {'id': uuid.uuid4().hex[:16], 'role': kind, 'content': text},
            }
        elif variant == 'deepseek':
            message = {'role': kind, 'content': text}
            record = {
                'type': kind + '/message',
                'time': time.time() * 1000,
                'data': message if kind == 'user' else {'message': message},
            }
        stream.write(json.dumps(record) + '\n')


def create_antigravity(session_id, cwd):
    home = antigravity_home()
    (home / 'conversations').mkdir(parents=True, exist_ok=True)
    (home / 'conversations' / (session_id + '.db')).touch()
    connection = sqlite3.connect(str(home / 'conversation_summaries.db'))
    try:
        connection.execute(
            'CREATE TABLE IF NOT EXISTS conversation_summaries ('
            'conversation_id text PRIMARY KEY, title text NOT NULL DEFAULT "", preview text NOT NULL DEFAULT "", '
            'step_count integer NOT NULL DEFAULT 0, last_modified_time datetime NOT NULL, '
            'workspace_uris text NOT NULL, parent_conversation_id text NOT NULL DEFAULT "", '
            'nesting_depth integer NOT NULL DEFAULT 0, last_user_input_time datetime NOT NULL)'
        )
        connection.execute(
            'INSERT OR REPLACE INTO conversation_summaries VALUES (?, "", "", 0, ?, ?, "", 0, ?)',
            (
                session_id,
                '0001-01-01 00:00:00+00:00',
                json.dumps([Path(cwd).resolve().as_uri()]),
                '0001-01-01 00:00:00+00:00',
            ),
        )
        connection.commit()
    finally:
        connection.close()


def create_kimi(session_id, cwd):
    home = Path(os.environ['KIMI_CODE_HOME'])
    directory = home / 'sessions' / 'fixture' / session_id
    (directory / 'agents' / 'main').mkdir(parents=True)
    (directory / 'agents' / 'main' / 'wire.jsonl').touch()
    state = {'id': session_id, 'cwd': cwd, 'createdAt': time.time() * 1000, 'updatedAt': time.time() * 1000}
    (directory / 'state.json').write_text(json.dumps(state))
    with (home / 'session_index.jsonl').open('a') as stream:
        stream.write(json.dumps({'sessionId': session_id, 'sessionDir': str(directory), 'workDir': cwd}) + '\n')


def config(session):
    return [
        {
            'id': 'mode',
            'name': 'Mode',
            'category': 'mode',
            'type': 'select',
            'currentValue': session['mode'],
            'options': [{'value': 'ask', 'name': 'Ask'}, {'value': 'auto', 'name': 'Auto'}],
        },
        {
            'id': 'model',
            'name': 'Model',
            'category': 'model',
            'type': 'select',
            'currentValue': session['model'],
            'options': [
                {
                    'group': 'fixture',
                    'name': 'Fixture',
                    'options': [{'value': 'fixture-fast', 'name': 'Fast'}, {'value': 'fixture-deep', 'name': 'Deep'}],
                }
            ],
        },
    ]


def open_session(params, session_id):
    server = next((item for item in params.get('mcpServers', []) if item.get('name') == 'outpost'), None)
    session = {
        'cwd': params['cwd'],
        'mode': 'ask',
        'model': 'fixture-fast',
        'mcp': server,
        'directories': params.get('additionalDirectories', []),
    }
    sessions[session_id] = session
    servers = [item.get('name') for item in params.get('mcpServers', [])]
    Path(params['cwd'], 'mcp-servers.json').write_text(json.dumps(servers))
    system = params.get('systemPrompt')
    meta_system = params.get('_meta', {}).get('antigravity', {}).get('systemPrompt', {}).get('append')
    if system:
        text = '\n'.join(block.get('text', '') for block in system['content'])
        Path(params['cwd'], 'system-prompt.txt').write_text(system['mode'] + ':' + text)
    elif isinstance(meta_system, str):
        Path(params['cwd'], 'system-prompt.txt').write_text('append:' + meta_system)
    return session


def mcp_call(session, tool, arguments):
    """Run Outpost's stdio MCP server like a coding tool would, and call one tool."""
    server = session['mcp']
    environment = dict(os.environ)
    if server:
        command = [server['command'], *server['args']]
        environment.update({item['name']: item['value'] for item in server['env']})
    else:
        # Kimi receives Outpost MCP through its plugin, bound by its own environment.
        command = [str(Path(os.environ['OUTPOST_STATE_DIRECTORY']) / 'bin' / 'outpost-terminal'), 'mcp']
    process = subprocess.Popen(
        command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, env=environment, cwd=session['cwd'], text=True
    )
    messages = [
        {'jsonrpc': '2.0', 'id': 1, 'method': 'initialize', 'params': {'protocolVersion': '2025-06-18'}},
        {'jsonrpc': '2.0', 'id': 2, 'method': 'tools/call', 'params': {'name': tool, 'arguments': arguments}},
    ]
    output, _ = process.communicate('\n'.join(json.dumps(message) for message in messages) + '\n', timeout=60)
    result = [json.loads(line) for line in output.splitlines() if line.strip()][-1]['result']
    return ('Error: ' if result.get('isError') else '') + result['content'][0]['text']


def prompt(identifier, params):
    try:
        run(identifier, params)
    except Exception as error:  # Every turn answers, so a fixture bug cannot hang a test.
        send(
            {'jsonrpc': '2.0', 'id': identifier, 'error': {'code': -32603, 'message': 'Fixture failed: ' + str(error)}}
        )


def run(identifier, params):
    session_id = params['sessionId']
    session = sessions[session_id]
    text = ' '.join(block.get('text', '') for block in params['prompt'] if block.get('type') == 'text')
    images = sum(1 for block in params['prompt'] if block.get('type') == 'image')
    # Attachments are links to files the agent reads with its own tools, within its directories.
    links = [block for block in params['prompt'] if block.get('type') == 'resource_link']
    cancelled.clear()
    notify(session_id, {'sessionUpdate': 'agent_thought_chunk', 'content': {'type': 'text', 'text': 'Considering.'}})
    tool = 'tool-' + uuid.uuid4().hex[:8]
    notify(
        session_id,
        {
            'sessionUpdate': 'tool_call',
            'toolCallId': tool,
            'title': 'Run fixture check',
            'kind': 'execute',
            'status': 'pending',
            'rawInput': {'command': 'fixture-check'},
        },
    )
    stop = 'end_turn'
    reply = 'Fixture reply to: ' + re.sub(r'^\[Outpost: [^\]]*\]\n', '', text).strip()[:200].replace('@', '')
    if 'identify clipboard pixels' in text:
        for block in params['prompt']:
            if block.get('type') == 'image':
                reply += ' clipboard sha256 ' + hashlib.sha256(base64.b64decode(block['data'])).hexdigest()
    if images:
        reply += ' (' + str(images) + ' image)'
    for link in links:
        path = unquote(urlparse(link['uri']).path)
        allowed = any(path.startswith(directory.rstrip('/') + '/') for directory in session['directories'])
        with open(path, 'rb') as attached:
            first = attached.readline().decode(errors='replace').strip()[:80]
        reply += ' (read ' + link['name'] + (': ' if allowed else ' outside its directories: ') + first + ')'
    if 'permission' in text:
        result = request(
            'session/request_permission',
            {
                'sessionId': session_id,
                'toolCall': {'toolCallId': tool, 'title': 'Run fixture check', 'kind': 'execute'},
                'options': [
                    {'optionId': 'allow', 'name': 'Allow', 'kind': 'allow_once'},
                    {'optionId': 'reject', 'name': 'Reject', 'kind': 'reject_once'},
                ],
            },
        )
        outcome = result['outcome']
        allowed = outcome.get('outcome') == 'selected' and outcome.get('optionId') == 'allow'
        if outcome.get('outcome') == 'cancelled':
            stop = 'cancelled'
        reply = 'Permission ' + ('granted' if allowed else 'denied') + '.'
    if 'crash' in text:
        sys.stdout.flush()
        os._exit(3)
    slow = re.search(r'\bslow (\d+(?:\.\d+)?)', text)
    if slow and stop == 'end_turn' and cancelled.wait(float(slow.group(1))):
        stop = 'cancelled'
    if 'wait' in text and stop == 'end_turn':
        notify(session_id, {'sessionUpdate': 'tool_call_update', 'toolCallId': tool, 'status': 'in_progress'})
        if cancelled.wait(60):
            stop = 'cancelled'
    if stop == 'end_turn':
        for chunk in ('running\n', 'checked\n'):
            notify(
                session_id,
                {
                    'sessionUpdate': 'tool_call_update',
                    'toolCallId': tool,
                    'status': 'in_progress',
                    '_meta': {'terminal_output_delta': {'terminal_id': tool, 'data': chunk}},
                },
            )
        notify(session_id, {'sessionUpdate': 'tool_call_update', 'toolCallId': tool, 'status': 'completed'})
        # Scripts apply to the user's own words; Outpost-composed prompts start with a header.
        direct = not text.startswith('[Outpost: ')
        match = re.search(r'(?:^|\s)message ([^:\n]+): (.+)', text) if direct else None
        if direct and text.startswith('list sessions'):
            reply = mcp_call(session, 'list_sessions', {})
        elif match:
            reply = mcp_call(session, 'message_session', {'session': match.group(1), 'message': match.group(2)})
        # A channel prompt's messages come after its header, then its instructions
        # ("You are @…"); quoted earlier replies may contain the same words.
        body, _, instructions = text.split('\n', 1)[-1].rpartition('\n\nYou are @')
        me = re.match(r'([a-z0-9-]+)', instructions) if body else None
        members = re.search(r'Members: ([^\n]+?)\.', instructions) if body else None
        last = '' if direct else body.split('\n')[-1]
        # "publish NAME" writes a file and publishes it with Outpost's MCP tool.
        instruction = text if direct else last
        if text.startswith('[Outpost: Scheduled'):
            instruction = text.split('\n', 1)[-1].split('\n\n', 1)[0]
        published = re.search(r'(?:^|\s)publish ([\w.-]+)', instruction)
        if published:
            path = os.path.join(session['cwd'], published.group(1))
            with open(path, 'w') as output:
                output.write('Fixture file ' + published.group(1) + '\n')
            mcp_call(session, 'publish_file', {'path': path})
        if re.search(r'pass(?:ing)? the floor', last, re.I) and me and members:
            others = [name for name in re.findall(r'@([a-z0-9-]+)', members.group(1)) if name != me.group(1)]
            if others:
                reply = 'Passing the floor to @' + others[0] + '.'

        message = 'msg-' + uuid.uuid4().hex[:8]
        middle = len(reply) // 2
        for part in (reply[:middle], reply[middle:]):
            notify(
                session_id,
                {
                    'sessionUpdate': 'agent_message_chunk',
                    'messageId': message,
                    'content': {'type': 'text', 'text': part},
                },
            )
        notify(session_id, {'sessionUpdate': 'usage_update', 'used': 1000, 'size': 100000})
    else:
        notify(session_id, {'sessionUpdate': 'tool_call_update', 'toolCallId': tool, 'status': 'failed'})
    append(session_id, 'user', text, session['cwd'])
    if stop == 'end_turn':
        append(session_id, 'assistant', reply, session['cwd'])
    send({'jsonrpc': '2.0', 'id': identifier, 'result': {'stopReason': stop}})


def handle(message):
    method, params, identifier = message.get('method'), message.get('params', {}), message.get('id')
    if method is None:
        entry = pending.get(identifier)
        if entry:
            entry[1] = message.get('result')
            entry[0].set()
        return
    if method == 'session/cancel':
        cancelled.set()
        return
    if identifier is None:
        return
    result = None
    if method == 'initialize':
        capabilities = {
            'loadSession': True,
            'promptCapabilities': {'image': True},
            'sessionCapabilities': {'additionalDirectories': {}},
        }
        if variant == 'claude':
            capabilities['sessionCapabilities']['systemPrompt'] = {}
            capabilities['mcpCapabilities'] = {'http': True}
        if variant == 'deepseek':
            capabilities.pop('loadSession')
            capabilities['sessionCapabilities']['resume'] = {}
        if variant == 'nex':
            capabilities['sessionCapabilities']['resume'] = {}
        if variant == 'antigravity':
            capabilities['_meta'] = {'antigravity': {'systemPrompt': {'append': True}}}
        result = {
            'protocolVersion': 1,
            'agentCapabilities': capabilities,
            'agentInfo': {'name': 'fixture-acp', 'title': 'Fixture ' + variant, 'version': '1.0.0'},
            'authMethods': [],
        }
    elif method == 'session/new':
        session_id = (
            ('session_' + uuid.uuid4().hex)
            if variant == 'kimi'
            else uuid.uuid4().hex[:8]
            if variant == 'nex'
            else str(uuid.uuid4())
        )
        if variant == 'opencode':
            import opencode_store

            session_id = 'ses_' + uuid.uuid4().hex
            opencode_store.create(session_id, params['cwd'])
        if variant == 'kimi':
            create_kimi(session_id, params['cwd'])
        if variant == 'antigravity':
            create_antigravity(session_id, params['cwd'])
        if variant == 'omp':
            path = store(session_id)
            path.parent.mkdir(parents=True, exist_ok=True)
            header = {'type': 'session', 'version': 3, 'id': session_id, 'cwd': params['cwd']}
            path.write_text(json.dumps({'type': 'title', 'v': 1, 'title': ''}) + '\n' + json.dumps(header) + '\n')
        if variant == 'nex':
            path = store(session_id)
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(
                json.dumps(
                    {
                        'type': 'session',
                        'time': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime()),
                        'cwd': params['cwd'],
                    }
                )
                + '\n'
            )
        if variant == 'deepseek':
            path = store(session_id)
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(
                json.dumps(
                    {
                        'type': 'session',
                        'version': 4,
                        'id': session_id,
                        'cwd': params['cwd'],
                        'createdAt': time.time() * 1000,
                    }
                )
                + '\n'
            )
        session = open_session(params, session_id)
        result = {'sessionId': session_id, 'configOptions': config(session)}
    elif method == ('session/resume' if variant in ('deepseek', 'nex') else 'session/load'):
        records = history(params['sessionId'])
        if records is None and variant == 'kimi':
            records = [] if store(params['sessionId']).parent.exists() else None
        if records is None:
            send({'jsonrpc': '2.0', 'id': identifier, 'error': {'code': -32002, 'message': 'Session not found'}})
            return
        session = open_session(params, params['sessionId'])
        # DeepSeek Harness's and Nex's session/resume, like ACP's, do not replay the conversation.
        for index, (kind, text) in enumerate([] if variant in ('deepseek', 'nex') else records):
            # Kimi Code replays each prompt joined with the reminders it added to it.
            if variant == 'kimi' and kind == 'user':
                text += '<system-reminder>\nToday is the fixture date.\n</system-reminder>'
            notify(
                params['sessionId'],
                {
                    'sessionUpdate': 'user_message_chunk' if kind == 'user' else 'agent_message_chunk',
                    'messageId': 'history-' + str(index),
                    'content': {'type': 'text', 'text': text},
                },
            )
        result = {'configOptions': config(session)}
    elif method == 'session/close':
        sessions.pop(params['sessionId'], None)
        result = {}
    elif method == 'session/set_config_option':
        session = sessions[params['sessionId']]
        session[params['configId']] = params['value']
        result = {'configOptions': config(session)}
    elif method == 'session/prompt':
        threading.Thread(target=prompt, args=(identifier, params), daemon=True).start()
        return
    else:
        send({'jsonrpc': '2.0', 'id': identifier, 'error': {'code': -32601, 'message': 'Method not found'}})
        return
    send({'jsonrpc': '2.0', 'id': identifier, 'result': result})


if '--version' in sys.argv:
    print('0.102.0')
    sys.exit(0)
for line in sys.stdin:
    if line.strip():
        handle(json.loads(line))
