BEGIN;

CREATE TABLE public.external_sources (
    tenant_id text NOT NULL REFERENCES public.tenants(id) ON DELETE CASCADE,
    project_id text NOT NULL,
    entity text NOT NULL CHECK (length(entity) BETWEEN 1 AND 500),
    definition jsonb NOT NULL CHECK (
        jsonb_typeof(definition) = 'object'
        AND coalesce(definition->>'status', '') IN ('ready', 'unsupported')
    ),
    server_key text CHECK (length(server_key) BETWEEN 1 AND 500),
    loaded_at timestamptz,
    loaded_rows bigint CHECK (loaded_rows >= 0),
    loaded_by text,
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, project_id, entity),
    CHECK ((definition->>'status' = 'ready') = (server_key IS NOT NULL)),
    FOREIGN KEY (tenant_id, project_id)
        REFERENCES public.projects(tenant_id, id) ON DELETE CASCADE
);

CREATE TABLE public.external_source_credentials (
    tenant_id text NOT NULL REFERENCES public.tenants(id) ON DELETE CASCADE,
    project_id text NOT NULL,
    server_key text NOT NULL CHECK (length(server_key) BETWEEN 1 AND 500),
    username text NOT NULL CHECK (
        length(username) BETWEEN 1 AND 128 AND username !~ '[[:cntrl:]]'
    ),
    key_id text NOT NULL,
    secret bytea NOT NULL,
    updated_by text NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, project_id, server_key),
    FOREIGN KEY (tenant_id, project_id)
        REFERENCES public.projects(tenant_id, id) ON DELETE CASCADE
);

ALTER TABLE public.external_sources ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.external_sources FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON public.external_sources
    USING (tenant_id = current_setting('app.tenant_id', true))
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true));

ALTER TABLE public.external_source_credentials ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.external_source_credentials FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON public.external_source_credentials
    USING (tenant_id = current_setting('app.tenant_id', true))
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true));

DO $$
BEGIN
    IF to_regrole('dataviz_runtime') IS NOT NULL THEN
        GRANT SELECT, INSERT, UPDATE, DELETE ON
            public.external_sources, public.external_source_credentials TO dataviz_runtime;
    END IF;
END $$;

INSERT INTO public.schema_migrations(version) VALUES (29);
COMMIT;
