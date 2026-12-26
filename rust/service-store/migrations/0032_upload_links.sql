BEGIN;

CREATE TABLE public.upload_links (
    tenant_id text NOT NULL REFERENCES public.tenants(id) ON DELETE CASCADE,
    id text NOT NULL,
    token_sha256 text NOT NULL CHECK (token_sha256 ~ '^[a-f0-9]{64}$'),
    project_id text NOT NULL,
    principal_id text NOT NULL,
    issuer text NOT NULL,
    source_name text NOT NULL CHECK (length(source_name) BETWEEN 1 AND 255),
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    claim_id text,
    claimed_until timestamptz,
    used_at timestamptz,
    source_key text,
    size_bytes bigint CHECK (size_bytes > 0),
    PRIMARY KEY (tenant_id, id),
    UNIQUE (tenant_id, token_sha256),
    CHECK (expires_at > created_at),
    CHECK ((claim_id IS NULL) = (claimed_until IS NULL)),
    CHECK ((used_at IS NULL) = (source_key IS NULL)),
    CHECK ((used_at IS NULL) = (size_bytes IS NULL)),
    FOREIGN KEY (tenant_id, project_id)
        REFERENCES public.projects(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX upload_links_principal_idx
    ON public.upload_links (tenant_id, principal_id, expires_at);

ALTER TABLE public.upload_links ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.upload_links FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON public.upload_links
    USING (tenant_id = current_setting('app.tenant_id', true))
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true));

DO $$
BEGIN
    IF to_regrole('dataviz_runtime') IS NOT NULL THEN
        GRANT SELECT, INSERT, UPDATE, DELETE ON public.upload_links TO dataviz_runtime;
    END IF;
END $$;

INSERT INTO public.schema_migrations(version) VALUES (32);
COMMIT;
