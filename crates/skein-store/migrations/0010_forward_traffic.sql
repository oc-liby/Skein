-- Skein schema v10: durable forward traffic history samples.
CREATE TABLE forward_traffic_samples (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    forward_id TEXT NOT NULL,
    service_id TEXT NOT NULL,
    node_id TEXT NOT NULL,
    sampled_at TEXT NOT NULL,
    path TEXT,
    connections_active INTEGER NOT NULL,
    connections_total INTEGER NOT NULL,
    connections_rejected INTEGER NOT NULL,
    bytes_sent INTEGER NOT NULL,
    bytes_received INTEGER NOT NULL,
    datagrams_sent INTEGER NOT NULL,
    datagrams_received INTEGER NOT NULL,
    last_connect_latency_ms REAL,
    last_error TEXT
);

CREATE INDEX idx_forward_traffic_samples_forward_time
    ON forward_traffic_samples(forward_id, sampled_at DESC);

CREATE INDEX idx_forward_traffic_samples_time
    ON forward_traffic_samples(sampled_at);
