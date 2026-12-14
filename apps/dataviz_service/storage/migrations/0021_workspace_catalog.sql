





BEGIN;

CREATE INDEX IF NOT EXISTS role_assignments_resource_idx
    ON role_assignments (tenant_id, scope, resource_id, principal_id);
CREATE INDEX IF NOT EXISTS permission_assignments_resource_idx
    ON permission_assignments (tenant_id, scope, resource_id, principal_id);

CREATE TABLE workspace_invitations (
    tenant_id text NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    id text NOT NULL CHECK (id ~ '^inv_[0-9a-f]{32}$'),
    scope text NOT NULL CHECK (scope IN ('organization', 'project')),
    resource_id text NOT NULL CHECK (length(resource_id) BETWEEN 1 AND 200),
    role text NOT NULL CHECK (role IN ('viewer', 'editor')),
    token_sha256 text NOT NULL CHECK (token_sha256 ~ '^[0-9a-f]{64}$'),
    invitee_principal_id text
        CHECK (invitee_principal_id IS NULL OR length(invitee_principal_id) BETWEEN 1 AND 200),
    label text CHECK (label IS NULL OR length(label) BETWEEN 1 AND 120),
    created_by text NOT NULL CHECK (length(created_by) BETWEEN 1 AND 200),
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    accepted_by text CHECK (accepted_by IS NULL OR length(accepted_by) BETWEEN 1 AND 200),
    accepted_at timestamptz,
    revoked_by text CHECK (revoked_by IS NULL OR length(revoked_by) BETWEEN 1 AND 200),
    revoked_at timestamptz,
    PRIMARY KEY (tenant_id, id),
    UNIQUE (tenant_id, token_sha256),
    CONSTRAINT workspace_invitations_bounded_ttl
        CHECK (expires_at > created_at AND expires_at <= created_at + interval '7 days'),
    CONSTRAINT workspace_invitations_accepted_together
        CHECK ((accepted_by IS NULL) = (accepted_at IS NULL)),
    CONSTRAINT workspace_invitations_revoked_together
        CHECK ((revoked_by IS NULL) = (revoked_at IS NULL)),
    CONSTRAINT workspace_invitations_single_outcome
        CHECK (accepted_at IS NULL OR revoked_at IS NULL)
);

CREATE INDEX workspace_invitations_pending_idx
    ON workspace_invitations (tenant_id, scope, resource_id, created_at)
    WHERE accepted_at IS NULL AND revoked_at IS NULL;

ALTER TABLE workspace_invitations ENABLE ROW LEVEL SECURITY;
ALTER TABLE workspace_invitations FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON workspace_invitations
    USING (tenant_id = current_setting('app.tenant_id', true))
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true));

DO $$
BEGIN
    IF to_regrole('dataviz_runtime') IS NOT NULL THEN
        GRANT SELECT, INSERT, UPDATE, DELETE ON workspace_invitations TO dataviz_runtime;
    END IF;
END $$;

INSERT INTO schema_migrations(version) VALUES (21);
COMMIT;
