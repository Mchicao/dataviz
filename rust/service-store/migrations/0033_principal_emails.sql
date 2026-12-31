BEGIN;

CREATE TABLE public.principal_emails (
    tenant_id text NOT NULL REFERENCES public.tenants(id) ON DELETE CASCADE,
    principal_id text NOT NULL,
    email text NOT NULL CHECK (length(email) BETWEEN 1 AND 254),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, principal_id)
);

ALTER TABLE public.principal_emails ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.principal_emails FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON public.principal_emails
    USING (tenant_id = current_setting('app.tenant_id', true))
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true));

DO $$
BEGIN
    IF to_regrole('dataviz_runtime') IS NOT NULL THEN
        GRANT SELECT, INSERT, UPDATE, DELETE ON public.principal_emails TO dataviz_runtime;
    END IF;
END $$;

INSERT INTO public.schema_migrations(version) VALUES (33);
COMMIT;
