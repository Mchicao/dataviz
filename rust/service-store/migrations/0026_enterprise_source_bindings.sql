BEGIN;

CREATE TABLE public.enterprise_source_bindings (
    tenant_id text NOT NULL,
    project_id text NOT NULL,
    source_id text NOT NULL,
    generation bigint NOT NULL CHECK (generation > 0),
    binding_kind text NOT NULL CHECK (binding_kind IN ('credential', 'managed')),
    active boolean NOT NULL,
    allowed_principals text[],
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, project_id, source_id),
    FOREIGN KEY (tenant_id, project_id) REFERENCES public.projects(tenant_id, id) ON DELETE CASCADE
);

ALTER TABLE public.enterprise_source_bindings ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.enterprise_source_bindings FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON public.enterprise_source_bindings
    USING (tenant_id = current_setting('app.tenant_id', true))
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true));

ALTER TABLE public.enterprise_documents
    ADD COLUMN IF NOT EXISTS binding_generation bigint CHECK (binding_generation > 0);

CREATE FUNCTION public.stamp_enterprise_document_binding() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    SELECT generation INTO NEW.binding_generation
    FROM public.enterprise_source_bindings
    WHERE tenant_id = NEW.tenant_id AND project_id = NEW.project_id AND source_id = NEW.source_id;
    IF NOT FOUND AND EXISTS (
        SELECT 1 FROM public.connector_credentials
        WHERE tenant_id = NEW.tenant_id AND project_id = NEW.project_id AND source_id = NEW.source_id
    ) THEN
        NEW.binding_generation := 1;
    END IF;
    RETURN NEW;
END $$;

CREATE TRIGGER stamp_enterprise_document_binding
BEFORE INSERT ON public.enterprise_documents
FOR EACH ROW WHEN (NEW.binding_generation IS NULL)
EXECUTE FUNCTION public.stamp_enterprise_document_binding();

DO $$
BEGIN
    IF to_regrole('dataviz_runtime') IS NOT NULL THEN
        GRANT SELECT, INSERT, UPDATE ON public.enterprise_source_bindings TO dataviz_runtime;
    END IF;
END $$;

INSERT INTO public.schema_migrations(version) VALUES (26);
COMMIT;
