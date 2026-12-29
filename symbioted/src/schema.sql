PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS sessions (
    id TEXT PRIMARY KEY,
    workspace TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS runs (
    id TEXT PRIMARY KEY,
    session TEXT NOT NULL REFERENCES sessions(id),
    request TEXT UNIQUE NOT NULL,
    finished INTEGER NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX IF NOT EXISTS one_active_run ON runs(session) WHERE finished = 0;
CREATE TABLE IF NOT EXISTS events (
    session TEXT NOT NULL REFERENCES sessions(id),
    seq INTEGER NOT NULL,
    payload BLOB NOT NULL,
    PRIMARY KEY(session, seq)
);

-- The transcript cannot grant permission. Keep payloads out of this table.
CREATE TABLE IF NOT EXISTS approvals (
    call TEXT PRIMARY KEY,
    run TEXT NOT NULL REFERENCES runs(id),
    actor TEXT NOT NULL,
    target TEXT NOT NULL,
    tool TEXT NOT NULL,
    args_sha256 TEXT NOT NULL,
    revision TEXT NOT NULL,
    policy TEXT NOT NULL,
    proposed_ms INTEGER NOT NULL,
    expires_ms INTEGER NOT NULL,
    decision TEXT NOT NULL DEFAULT 'pending',
    decided_ms INTEGER,
    outcome TEXT NOT NULL DEFAULT 'pending',
    finished_ms INTEGER
);
