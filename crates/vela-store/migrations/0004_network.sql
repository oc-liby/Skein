CREATE TABLE network_configs (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    network_id TEXT NOT NULL,
    node_name TEXT NOT NULL,
    coordination_url TEXT NOT NULL,
    relay_url TEXT,
    ca_file TEXT,
    ca_cert_pem TEXT,
    interface_name TEXT,
    listen_port INTEGER,
    direct_mode TEXT NOT NULL,
    enable_tun INTEGER NOT NULL,
    auto_connect INTEGER NOT NULL,
    updated_at TEXT NOT NULL
);
