"""Subset of OpenCode's SQLite store shared by the terminal and ACP fixtures."""

import json
import os
import sqlite3
import time
import uuid
from pathlib import Path


def create(session_id, cwd):
    path = Path(os.environ['OPENCODE_DB'])
    path.parent.mkdir(parents=True, exist_ok=True)
    with sqlite3.connect(path) as db:
        db.executescript("""
            CREATE TABLE IF NOT EXISTS session (id TEXT PRIMARY KEY, directory, parent_id, time_created, time_updated);
            CREATE TABLE IF NOT EXISTS message (id TEXT PRIMARY KEY, session_id, time_created, time_updated, data);
            CREATE TABLE IF NOT EXISTS part (id TEXT PRIMARY KEY, session_id, message_id, data);
        """)
        now = int(time.time() * 1000)
        db.execute('INSERT INTO session VALUES (?, ?, NULL, ?, ?)', (session_id, cwd, now, now))


def append(session_id, role, text):
    now = int(time.time() * 1000)
    identifier = 'msg_' + uuid.uuid4().hex
    info = {'role': role, 'time': {'created': now}}
    with sqlite3.connect(os.environ['OPENCODE_DB']) as db:
        if role == 'assistant':
            info['finish'] = 'stop'
            info['time']['completed'] = now
            info['parentID'] = db.execute(
                'SELECT id FROM message WHERE session_id=? ORDER BY rowid DESC LIMIT 1', (session_id,)
            ).fetchone()[0]
        db.execute('INSERT INTO message VALUES (?,?,?,?,?)', (identifier, session_id, now, now, json.dumps(info)))
        part = json.dumps({'type': 'text', 'text': text})
        db.execute('INSERT INTO part VALUES (?,?,?,?)', ('prt_' + uuid.uuid4().hex, session_id, identifier, part))


def history(session_id):
    with sqlite3.connect(os.environ['OPENCODE_DB']) as db:
        if not db.execute('SELECT 1 FROM session WHERE id=?', (session_id,)).fetchone():
            return None
        rows = db.execute(
            'SELECT m.data, p.data FROM message m JOIN part p ON m.id=p.message_id WHERE m.session_id=? ORDER BY m.rowid',
            (session_id,),
        )
        return [(json.loads(info)['role'], json.loads(part)['text']) for info, part in rows]
