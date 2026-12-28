-- Skein schema v2: per-host SSH verification, algorithm preferences, and
-- reconnect policy. No secret material is stored in any column.

ALTER TABLE hosts ADD COLUMN host_key_policy TEXT NOT NULL DEFAULT 'accept_new'
    CHECK (host_key_policy IN ('strict', 'accept_new', 'insecure'));

ALTER TABLE hosts ADD COLUMN known_hosts_path TEXT;
ALTER TABLE hosts ADD COLUMN host_key_pin TEXT;
ALTER TABLE hosts ADD COLUMN ssh_preferences_json TEXT NOT NULL DEFAULT '{}';

ALTER TABLE hosts ADD COLUMN reconnect_enabled INTEGER NOT NULL DEFAULT 1
    CHECK (reconnect_enabled IN (0, 1));

ALTER TABLE hosts ADD COLUMN reconnect_max_attempts INTEGER NOT NULL DEFAULT 5
    CHECK (reconnect_max_attempts BETWEEN 1 AND 100);

ALTER TABLE hosts ADD COLUMN reconnect_initial_delay_ms INTEGER NOT NULL DEFAULT 500
    CHECK (reconnect_initial_delay_ms BETWEEN 50 AND 60000);

ALTER TABLE hosts ADD COLUMN reconnect_max_delay_ms INTEGER NOT NULL DEFAULT 30000
    CHECK (reconnect_max_delay_ms BETWEEN 50 AND 300000);

CREATE INDEX idx_hosts_credential_ref ON hosts(credential_ref)
    WHERE credential_ref IS NOT NULL;

CREATE INDEX idx_credentials_kind ON credentials(kind);
