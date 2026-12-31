BEGIN;
SET LOCAL lock_timeout = '5s';

ALTER TABLE public.schema_migrations ADD COLUMN minimum_reader integer
    CHECK (minimum_reader BETWEEN 36 AND version);
ALTER TABLE public.jobs ADD CONSTRAINT jobs_state_consistent CHECK (
    attempt <= max_attempts AND (status <> 'PENDING' OR attempt < max_attempts)
    AND (status = 'RUNNING') = (lease_token IS NOT NULL)
    AND (status <> 'RUNNING' OR (lease_expires_at IS NOT NULL AND started_at IS NOT NULL))
    AND (status IN ('COMPLETED','FAILED','CANCELLED')) = (completed_at IS NOT NULL)
    AND (completed_at IS NULL OR lease_expires_at IS NULL)
) NOT VALID;
ALTER TABLE public.tabular_refresh_runs ADD CONSTRAINT refresh_state_consistent CHECK (
    attempt <= max_attempts
    AND (status = 'running') = (lease_token IS NOT NULL)
    AND (status = 'running') = (lease_expires_at IS NOT NULL)
    AND (status <> 'running' OR started_at IS NOT NULL)
    AND (status NOT IN ('pending','running')) = (finished_at IS NOT NULL)
) NOT VALID;
ALTER TABLE public.upload_links ADD CONSTRAINT consumed_link_unclaimed
    CHECK (used_at IS NULL OR claim_id IS NULL) NOT VALID;

CREATE TABLE public.pending_source_observations (
    tenant_id text NOT NULL,
    version_id text NOT NULL,
    datasource text NOT NULL,
    checked_at timestamptz NOT NULL,
    retry_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, version_id, datasource, checked_at),
    FOREIGN KEY (tenant_id, version_id) REFERENCES public.versions(tenant_id,id) ON DELETE CASCADE
);
CREATE TABLE public.write_receipts (
    tenant_id text NOT NULL REFERENCES public.tenants(id) ON DELETE CASCADE,
    principal_id text NOT NULL,
    operation text NOT NULL,
    key_digest text NOT NULL CHECK (length(key_digest) = 64),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id,principal_id,operation,key_digest)
);

ALTER TABLE public.pending_source_observations ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.pending_source_observations FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON public.pending_source_observations
    USING (tenant_id = current_setting('app.tenant_id',true))
    WITH CHECK (tenant_id = current_setting('app.tenant_id',true));
ALTER TABLE public.write_receipts ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.write_receipts FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON public.write_receipts
    USING (tenant_id = current_setting('app.tenant_id',true))
    WITH CHECK (tenant_id = current_setting('app.tenant_id',true));

DO $$
BEGIN
    IF to_regrole('dataviz_runtime') IS NOT NULL THEN
        GRANT SELECT, INSERT, UPDATE, DELETE ON public.pending_source_observations TO dataviz_runtime;
        GRANT SELECT, INSERT ON public.write_receipts TO dataviz_runtime;
        REVOKE UPDATE, DELETE ON public.write_receipts FROM dataviz_runtime;
        REVOKE INSERT, UPDATE, DELETE ON public.schema_migrations FROM dataviz_runtime;
    END IF;
END $$;
INSERT INTO public.schema_migrations(version) VALUES (36);
COMMIT;
