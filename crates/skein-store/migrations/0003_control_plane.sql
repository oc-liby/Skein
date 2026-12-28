-- Skein schema v3: proxy/jump host configuration and operational query indexes.
-- Secrets remain outside SQLite; proxy credentials are referenced by ID only.

ALTER TABLE hosts ADD COLUMN proxy_url TEXT;
ALTER TABLE hosts ADD COLUMN proxy_credential_ref TEXT;
ALTER TABLE hosts ADD COLUMN jump_host_ids_json TEXT NOT NULL DEFAULT '[]';

CREATE INDEX idx_hosts_proxy_credential_ref ON hosts(proxy_credential_ref)
    WHERE proxy_credential_ref IS NOT NULL;
CREATE INDEX idx_event_log_ts ON event_log(ts);
CREATE INDEX idx_audit_log_method ON audit_log(method);
CREATE INDEX idx_audit_log_outcome ON audit_log(outcome);
CREATE INDEX idx_audit_log_resource ON audit_log(resource_type, resource_id);
