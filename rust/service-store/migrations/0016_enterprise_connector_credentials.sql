BEGIN;

CREATE TABLE connector_credentials (
    tenant_id text NOT NULL,
    source_id text NOT NULL CHECK (length(source_id) BETWEEN 1 AND 200),
    key_id text NOT NULL CHECK (length(key_id) BETWEEN 1 AND 64),
    ciphertext bytea NOT NULL CHECK (octet_length(ciphertext) BETWEEN 28 AND 4194304),
    created_by text NOT NULL CHECK (length(created_by) BETWEEN 1 AND 200),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id,source_id)
);
ALTER TABLE connector_credentials ENABLE ROW LEVEL SECURITY;
ALTER TABLE connector_credentials FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON connector_credentials
    USING (tenant_id=current_setting('app.tenant_id',true))
    WITH CHECK (tenant_id=current_setting('app.tenant_id',true));

INSERT INTO schema_migrations(version) VALUES (16);
COMMIT;
