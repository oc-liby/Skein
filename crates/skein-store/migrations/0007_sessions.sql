-- Skein schema v7: durable session checkpoints for daemon crash recovery.
-- Output bytes stay in memory; only non-secret reconnect metadata is stored.

CREATE TABLE sessions (
    id TEXT PRIMARY KEY NOT NULL,
    host_id TEXT NOT NULL REFERENCES hosts(id) ON DELETE CASCADE,
    term TEXT NOT NULL,
    cols INTEGER NOT NULL CHECK (cols BETWEEN 1 AND 1000),
    rows INTEGER NOT NULL CHECK (rows BETWEEN 1 AND 1000),
    pixel_width INTEGER NOT NULL DEFAULT 0,
    pixel_height INTEGER NOT NULL DEFAULT 0,
    encoding TEXT NOT NULL,
    output_buffer_bytes INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX idx_sessions_host_id ON sessions(host_id);
CREATE INDEX idx_sessions_updated_at ON sessions(updated_at);
