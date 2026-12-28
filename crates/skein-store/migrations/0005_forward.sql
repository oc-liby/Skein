CREATE TABLE services (
    id TEXT PRIMARY KEY NOT NULL,
    network_id TEXT NOT NULL,
    name TEXT NOT NULL COLLATE NOCASE,
    node_id TEXT NOT NULL,
    protocol TEXT NOT NULL CHECK (protocol IN ('tcp', 'udp')),
    remote_virtual_ip TEXT NOT NULL,
    remote_port INTEGER NOT NULL CHECK (remote_port BETWEEN 1 AND 65535),
    policy_json TEXT NOT NULL,
    revision INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE UNIQUE INDEX idx_services_network_name
    ON services(network_id, name COLLATE NOCASE);

CREATE TABLE forwards (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL COLLATE NOCASE,
    service_id TEXT NOT NULL REFERENCES services(id) ON DELETE RESTRICT,
    network_id TEXT NOT NULL,
    node_id TEXT NOT NULL,
    protocol TEXT NOT NULL CHECK (protocol IN ('tcp', 'udp')),
    bind_address TEXT NOT NULL,
    local_port INTEGER NOT NULL CHECK (local_port BETWEEN 1 AND 65535),
    remote_virtual_ip TEXT NOT NULL,
    remote_port INTEGER NOT NULL CHECK (remote_port BETWEEN 1 AND 65535),
    enabled INTEGER NOT NULL,
    status TEXT NOT NULL,
    max_connections INTEGER NOT NULL,
    idle_timeout_ms INTEGER NOT NULL,
    allow_non_loopback INTEGER NOT NULL,
    last_error_json TEXT,
    revision INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE UNIQUE INDEX idx_forwards_network_name
    ON forwards(network_id, name COLLATE NOCASE);

CREATE UNIQUE INDEX idx_forwards_bind_unique
    ON forwards(protocol, bind_address, local_port);

CREATE INDEX idx_forwards_service_id ON forwards(service_id);
CREATE INDEX idx_forwards_node_id ON forwards(node_id);
CREATE INDEX idx_forwards_enabled ON forwards(enabled);
