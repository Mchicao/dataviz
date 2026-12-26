BEGIN;

CREATE TABLE public.data_role_members (
    tenant_id text NOT NULL REFERENCES public.tenants(id) ON DELETE CASCADE,
    project_id text NOT NULL,
    role_name text NOT NULL CHECK (
        length(role_name) BETWEEN 1 AND 200
        AND btrim(role_name) = role_name
        AND role_name !~ '[[:cntrl:]]'
    ),
    principal_id text NOT NULL CHECK (
        length(principal_id) BETWEEN 1 AND 200
        AND btrim(principal_id) = principal_id
        AND principal_id !~ '[[:cntrl:]]'
    ),
    created_by text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, project_id, role_name, principal_id),
    FOREIGN KEY (tenant_id, project_id)
        REFERENCES public.projects(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX data_role_members_principal_idx
    ON public.data_role_members (tenant_id, project_id, principal_id);

ALTER TABLE public.data_role_members ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.data_role_members FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON public.data_role_members
    USING (tenant_id = current_setting('app.tenant_id', true))
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true));

DO $$
BEGIN
    IF to_regrole('dataviz_runtime') IS NOT NULL THEN
        GRANT SELECT, INSERT, DELETE ON public.data_role_members TO dataviz_runtime;
    END IF;
END $$;

INSERT INTO public.schema_migrations(version) VALUES (28);
COMMIT;
