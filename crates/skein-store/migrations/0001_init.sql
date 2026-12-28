-- Skein schema v1: local-first configuration, operations, and auditability.
-- Secrets are never stored here in plaintext; hosts only carry credential_ref.

CREATE TABLE groups (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL COLLATE NOCASE UNIQUE,
    description TEXT,
    sort_order INTEGER NOT NULL DEFAULT 0,
    revision INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE hosts (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    hostname TEXT NOT NULL,
    port INTEGER NOT NULL CHECK (port BETWEEN 1 AND 65535),
    username TEXT NOT NULL,
    description TEXT,
    group_id TEXT REFERENCES groups(id) ON DELETE SET NULL,
    credential_ref TEXT,
    network_node_id TEXT,
    connect_timeout_ms INTEGER NOT NULL DEFAULT 10000
        CHECK (connect_timeout_ms BETWEEN 500 AND 120000),
    keepalive_interval_s INTEGER NOT NULL DEFAULT 30
        CHECK (keepalive_interval_s = 0 OR keepalive_interval_s BETWEEN 5 AND 3600),
    keepalive_max_misses INTEGER NOT NULL DEFAULT 3
        CHECK (keepalive_max_misses BETWEEN 1 AND 20),
    encoding TEXT NOT NULL DEFAULT 'utf-8',
    revision INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX idx_hosts_name ON hosts(name COLLATE NOCASE);
CREATE INDEX idx_hosts_hostname ON hosts(hostname COLLATE NOCASE);
CREATE INDEX idx_hosts_group_id ON hosts(group_id);
CREATE INDEX idx_hosts_updated_at ON hosts(updated_at);

CREATE TABLE host_tags (
    host_id TEXT NOT NULL REFERENCES hosts(id) ON DELETE CASCADE,
    tag TEXT NOT NULL,
    position INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (host_id, tag)
);

CREATE INDEX idx_host_tags_tag ON host_tags(tag COLLATE NOCASE);

-- Credential metadata only. Secret bytes are held by an OS keychain-backed
-- vault, never by this table and never returned over local IPC.
CREATE TABLE credentials (
    id TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL,
    label TEXT NOT NULL,
    fingerprint TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE operations (
    id TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL,
    status TEXT NOT NULL CHECK (
        status IN ('queued', 'running', 'succeeded', 'failed', 'cancelled', 'interrupted')
    ),
    resource_id TEXT,
    progress REAL,
    message TEXT,
    result_json TEXT,
    error_json TEXT,
    request_id TEXT,
    created_at TEXT NOT NULL,
    started_at TEXT,
    finished_at TEXT
);

CREATE INDEX idx_operations_status ON operations(status);
CREATE INDEX idx_operations_created_at ON operations(created_at);

CREATE TABLE idempotency_records (
    key TEXT PRIMARY KEY NOT NULL,
    method TEXT NOT NULL,
    request_hash TEXT NOT NULL,
    response_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL
);

CREATE INDEX idx_idempotency_expires_at ON idempotency_records(expires_at);

CREATE TABLE event_log (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id TEXT NOT NULL UNIQUE,
    ts TEXT NOT NULL,
    topic TEXT NOT NULL,
    resource_id TEXT,
    request_id TEXT,
    payload_json TEXT NOT NULL
);

CREATE INDEX idx_event_log_topic_seq ON event_log(topic, seq);

CREATE TABLE audit_log (
    id TEXT PRIMARY KEY NOT NULL,
    ts TEXT NOT NULL,
    request_id TEXT,
    actor TEXT NOT NULL,
    method TEXT NOT NULL,
    resource_type TEXT,
    resource_id TEXT,
    outcome TEXT NOT NULL,
    error_code TEXT,
    idempotency_key TEXT,
    details_json TEXT
);

CREATE INDEX idx_audit_log_ts ON audit_log(ts);
CREATE INDEX idx_audit_log_request ON audit_log(request_id);

CREATE TABLE settings (
    key TEXT PRIMARY KEY NOT NULL,
    value_json TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
