CREATE TABLE IF NOT EXISTS gateway_events (
    seq INTEGER PRIMARY KEY, at_ms INTEGER NOT NULL, id TEXT NOT NULL,
    account TEXT NOT NULL, login TEXT NOT NULL, workstation TEXT NOT NULL,
    revision TEXT NOT NULL, operation TEXT NOT NULL, bytes INTEGER NOT NULL,
    status INTEGER, results INTEGER, notice_sha256 TEXT
);

-- Pairing IDs are immutable. Keep the label when the credential is deleted.
CREATE TABLE IF NOT EXISTS gateway_server_names (
    id TEXT PRIMARY KEY, name TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS gateway_recordings (
    id TEXT PRIMARY KEY, target TEXT NOT NULL, session TEXT NOT NULL,
    duration_us INTEGER, reason TEXT,
    frame_count INTEGER NOT NULL DEFAULT 0, display_bytes INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS gateway_frames (
    recording TEXT NOT NULL, seq INTEGER NOT NULL, elapsed_us INTEGER NOT NULL,
    kind TEXT NOT NULL, bytes INTEGER NOT NULL, data BLOB,
    PRIMARY KEY(recording, seq)
) WITHOUT ROWID;
