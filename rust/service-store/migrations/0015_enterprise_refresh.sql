BEGIN;

CREATE TABLE enterprise_refresh_schedules (
    tenant_id text NOT NULL,
    id text NOT NULL,
    project_id text NOT NULL,
    version_id text NOT NULL,
    source_id text NOT NULL CHECK (length(source_id) BETWEEN 1 AND 200),
    principal_id text NOT NULL CHECK (length(principal_id) BETWEEN 1 AND 200),
    generation text NOT NULL,
    interval_seconds integer NOT NULL CHECK (interval_seconds BETWEEN 60 AND 604800),
    next_due_at timestamptz NOT NULL,
    enabled boolean NOT NULL DEFAULT true,
    PRIMARY KEY (tenant_id,id),
    UNIQUE (tenant_id,project_id,source_id),
    FOREIGN KEY (tenant_id,project_id) REFERENCES projects(tenant_id,id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id,version_id) REFERENCES versions(tenant_id,id) ON DELETE CASCADE
);
CREATE INDEX enterprise_refresh_due ON enterprise_refresh_schedules(tenant_id,next_due_at) WHERE enabled;
ALTER TABLE enterprise_refresh_schedules ENABLE ROW LEVEL SECURITY;
ALTER TABLE enterprise_refresh_schedules FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON enterprise_refresh_schedules
    USING (tenant_id=current_setting('app.tenant_id',true))
    WITH CHECK (tenant_id=current_setting('app.tenant_id',true));

INSERT INTO schema_migrations(version) VALUES (15);
COMMIT;
