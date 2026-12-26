BEGIN;

ALTER TABLE public.api_quotas
    ADD COLUMN queued_jobs integer NOT NULL DEFAULT 100 CHECK (queued_jobs >= 0),
    ADD COLUMN principal_requests_per_minute integer
        CHECK (principal_requests_per_minute >= 0),
    ADD COLUMN principal_requests_per_day integer
        CHECK (principal_requests_per_day >= 0);

CREATE TABLE public.api_principal_usage (
    tenant_id text NOT NULL REFERENCES public.tenants(id) ON DELETE CASCADE,
    principal_id text NOT NULL,
    bucket_kind text NOT NULL CHECK (bucket_kind IN ('minute','day')),
    bucket_start timestamptz NOT NULL,
    request_count integer NOT NULL CHECK (request_count >= 0),
    PRIMARY KEY (tenant_id, principal_id, bucket_kind, bucket_start)
);

ALTER TABLE public.api_principal_usage ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.api_principal_usage FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON public.api_principal_usage
    USING (tenant_id = current_setting('app.tenant_id', true))
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true));

DO $$
BEGIN
    IF to_regrole('dataviz_runtime') IS NOT NULL THEN
        GRANT SELECT, INSERT, UPDATE, DELETE ON public.api_principal_usage TO dataviz_runtime;
    END IF;
END $$;

INSERT INTO public.schema_migrations(version) VALUES (31);
COMMIT;
