BEGIN;

CREATE TABLE enterprise_documents (
    tenant_id text NOT NULL,
    project_id text NOT NULL,
    source_id text NOT NULL CHECK (length(source_id) BETWEEN 1 AND 200),
    document_id text NOT NULL CHECK (length(document_id) BETWEEN 1 AND 512),
    payload jsonb NOT NULL CHECK (jsonb_typeof(payload)='object'),
    readers text[] NOT NULL DEFAULT '{}',
    search_text text NOT NULL,
    expires_at timestamptz,
    PRIMARY KEY (tenant_id,project_id,source_id,document_id),
    FOREIGN KEY (tenant_id,project_id) REFERENCES projects(tenant_id,id) ON DELETE CASCADE
);
CREATE INDEX enterprise_documents_expiry ON enterprise_documents(tenant_id,expires_at)
    WHERE expires_at IS NOT NULL;
ALTER TABLE enterprise_documents ENABLE ROW LEVEL SECURITY;
ALTER TABLE enterprise_documents FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON enterprise_documents
    USING (tenant_id=current_setting('app.tenant_id',true))
    WITH CHECK (tenant_id=current_setting('app.tenant_id',true));

INSERT INTO schema_migrations(version) VALUES (14);
COMMIT;
