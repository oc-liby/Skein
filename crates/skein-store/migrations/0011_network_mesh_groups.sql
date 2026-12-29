-- Skein schema v11: local pointer to the last small-mesh group selected for
-- this node. The coordination server remains authoritative for membership;
-- this table never stores admin credentials, private keys, or tokens.
CREATE TABLE network_mesh_groups (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    network_id TEXT NOT NULL,
    group_id TEXT NOT NULL,
    group_name TEXT NOT NULL,
    node_ids_json TEXT NOT NULL DEFAULT '[]',
    all_nodes INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL
);
