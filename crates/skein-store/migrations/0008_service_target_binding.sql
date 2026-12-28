-- Skein schema v8: explicit target binding for target-side loopback service proxies.
ALTER TABLE services
    ADD COLUMN target_binding_json TEXT NOT NULL DEFAULT '{"mode":"virtual_ip"}';

ALTER TABLE forwards
    ADD COLUMN target_binding_json TEXT NOT NULL DEFAULT '{"mode":"virtual_ip"}';
