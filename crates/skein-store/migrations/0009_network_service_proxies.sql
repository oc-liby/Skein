-- Skein schema v9: persist the embedded-node service proxy allowlist.
ALTER TABLE network_configs
    ADD COLUMN service_proxies_json TEXT NOT NULL DEFAULT '[]';
