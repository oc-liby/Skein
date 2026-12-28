ALTER TABLE network_configs
    ADD COLUMN failover_coordination_urls_json TEXT NOT NULL DEFAULT '[]';

ALTER TABLE network_configs
    ADD COLUMN failover_relay_urls_json TEXT NOT NULL DEFAULT '[]';
