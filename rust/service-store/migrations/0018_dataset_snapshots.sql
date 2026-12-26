BEGIN;

CREATE TABLE dataset_snapshots (
    tenant_id text NOT NULL REFERENCES tenants(id),
    manifest_sha256 text NOT NULL CHECK (manifest_sha256 ~ '^[0-9a-f]{64}$'),
    manifest_key text NOT NULL,
    manifest jsonb NOT NULL CHECK (jsonb_typeof(manifest) = 'object'),
    logical_content_sha256 text NOT NULL CHECK (logical_content_sha256 ~ '^[0-9a-f]{64}$'),
    total_rows bigint NOT NULL CHECK (total_rows >= 0),
    physical_bytes bigint NOT NULL CHECK (physical_bytes > 0),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, manifest_sha256)
);

CREATE TABLE version_dataset_bindings (
    tenant_id text NOT NULL,
    version_id text NOT NULL,
    datasource text NOT NULL CHECK (length(datasource) > 0),
    manifest_sha256 text NOT NULL,
    dataset_name text NOT NULL CHECK (length(dataset_name) > 0),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, version_id, datasource),
    FOREIGN KEY (tenant_id, version_id) REFERENCES versions(tenant_id, id),
    FOREIGN KEY (tenant_id, manifest_sha256)
        REFERENCES dataset_snapshots(tenant_id, manifest_sha256)
);
CREATE INDEX version_dataset_reachability
    ON version_dataset_bindings(tenant_id, manifest_sha256);
ALTER TABLE versions ADD COLUMN dataset_binding_sha256 text
    CHECK (dataset_binding_sha256 ~ '^[0-9a-f]{64}$');

ALTER TABLE dataset_snapshots ENABLE ROW LEVEL SECURITY;
ALTER TABLE dataset_snapshots FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON dataset_snapshots
    USING (tenant_id=current_setting('app.tenant_id',true))
    WITH CHECK (tenant_id=current_setting('app.tenant_id',true));
ALTER TABLE version_dataset_bindings ENABLE ROW LEVEL SECURITY;
ALTER TABLE version_dataset_bindings FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON version_dataset_bindings
    USING (tenant_id=current_setting('app.tenant_id',true))
    WITH CHECK (tenant_id=current_setting('app.tenant_id',true));

CREATE FUNCTION guard_dataset_immutable() RETURNS trigger AS $$
BEGIN
    RAISE EXCEPTION 'dataset snapshots and bindings are immutable';
END;
$$ LANGUAGE plpgsql;
CREATE TRIGGER dataset_snapshot_immutable BEFORE UPDATE OR DELETE ON dataset_snapshots
    FOR EACH ROW EXECUTE FUNCTION guard_dataset_immutable();
CREATE TRIGGER dataset_binding_immutable BEFORE UPDATE OR DELETE ON version_dataset_bindings
    FOR EACH ROW EXECUTE FUNCTION guard_dataset_immutable();

CREATE FUNCTION guard_dataset_binding_insert() RETURNS trigger AS $$
DECLARE frozen text;
BEGIN
    SELECT dataset_binding_sha256 INTO frozen FROM versions
        WHERE tenant_id=NEW.tenant_id AND id=NEW.version_id FOR UPDATE;
    IF frozen IS NOT NULL THEN
        RAISE EXCEPTION 'version dataset binding set is write-once';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;
CREATE TRIGGER dataset_binding_insert_fence BEFORE INSERT ON version_dataset_bindings
    FOR EACH ROW EXECUTE FUNCTION guard_dataset_binding_insert();

CREATE FUNCTION guard_dataset_binding_digest() RETURNS trigger AS $$
BEGIN
    IF OLD.dataset_binding_sha256 IS NOT NULL
       AND NEW.dataset_binding_sha256 IS DISTINCT FROM OLD.dataset_binding_sha256 THEN
        RAISE EXCEPTION 'version dataset binding digest is write-once';
    END IF;
    IF OLD.dataset_binding_sha256 IS NOT NULL AND NEW.datasets IS DISTINCT FROM OLD.datasets THEN
        RAISE EXCEPTION 'bound legacy dataset payload is frozen until verified retirement';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;
CREATE TRIGGER dataset_binding_digest_fence BEFORE UPDATE ON versions
    FOR EACH ROW EXECUTE FUNCTION guard_dataset_binding_digest();

INSERT INTO schema_migrations(version) VALUES (18);
COMMIT;
