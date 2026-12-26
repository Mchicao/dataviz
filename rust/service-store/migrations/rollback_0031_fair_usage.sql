BEGIN;
SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
DROP TABLE IF EXISTS public.api_principal_usage;
ALTER TABLE public.api_quotas
    DROP COLUMN IF EXISTS queued_jobs,
    DROP COLUMN IF EXISTS principal_requests_per_minute,
    DROP COLUMN IF EXISTS principal_requests_per_day;
DELETE FROM public.schema_migrations WHERE version = 31;
COMMIT;
