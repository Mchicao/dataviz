








BEGIN;

SET LOCAL lock_timeout = '5s';
ALTER TABLE connector_credentials RENAME TO connector_credentials_legacy_0016;

CREATE TABLE connector_credentials (
    tenant_id text NOT NULL,
    project_id varchar NOT NULL CHECK (length(project_id) BETWEEN 1 AND 200),
    source_id text NOT NULL CHECK (length(source_id) BETWEEN 1 AND 200),
    key_id text NOT NULL CHECK (length(key_id) BETWEEN 1 AND 64),
    ciphertext bytea NOT NULL CHECK (octet_length(ciphertext) BETWEEN 28 AND 4194304),
    created_by text NOT NULL CHECK (length(created_by) BETWEEN 1 AND 200),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id,project_id,source_id)
);
ALTER TABLE connector_credentials ENABLE ROW LEVEL SECURITY;
ALTER TABLE connector_credentials FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON connector_credentials
    USING (tenant_id=current_setting('app.tenant_id',true))
    WITH CHECK (tenant_id=current_setting('app.tenant_id',true));

DO $$
BEGIN
    IF to_regrole('dataviz_runtime') IS NOT NULL THEN
        GRANT USAGE ON SCHEMA public TO dataviz_runtime;
        GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO dataviz_runtime;
        REVOKE ALL ON connector_credentials_legacy_0016 FROM dataviz_runtime;
        GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO dataviz_runtime;
        ALTER DEFAULT PRIVILEGES IN SCHEMA public
            GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO dataviz_runtime;
        ALTER DEFAULT PRIVILEGES IN SCHEMA public
            GRANT USAGE, SELECT ON SEQUENCES TO dataviz_runtime;
    END IF;
END $$;

INSERT INTO schema_migrations(version) VALUES (17);
COMMIT;
