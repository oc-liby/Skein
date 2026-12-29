-- Skein schema v12: saved coordination server profiles for the desktop client.
-- admin_* columns store local filesystem paths only; certificate, key, and
-- token contents must never be written to this table.
CREATE TABLE network_servers (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    coordination_url TEXT NOT NULL,
    relay_url TEXT,
    failover_coordination_urls_json TEXT NOT NULL DEFAULT '[]',
    failover_relay_urls_json TEXT NOT NULL DEFAULT '[]',
    ca_file TEXT,
    network_id TEXT,
    network_name TEXT,
    admin_url TEXT,
    admin_cert_file TEXT,
    admin_key_file TEXT,
    admin_ca_file TEXT,
    ssh_host_id TEXT,
    admin_remote_host TEXT,
    admin_remote_port INTEGER,
    tunnel_local_port INTEGER,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
