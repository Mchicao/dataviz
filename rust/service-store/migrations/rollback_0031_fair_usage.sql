BEGIN;
SET LOCAL lock_timeout = '5s';
SET LOCAL row_security = off;
SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
LOCK TABLE public.api_principal_usage, public.api_quotas IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF (SELECT max(version) FROM public.schema_migrations) IS DISTINCT FROM 31 THEN
        RAISE EXCEPTION 'Rollback requires migration 31 to be the latest version';
    END IF;
    IF EXISTS (SELECT 1 FROM public.api_principal_usage)
        OR EXISTS (SELECT 1 FROM public.api_quotas WHERE queued_jobs <> 100 OR principal_requests_per_minute IS NOT NULL OR principal_requests_per_day IS NOT NULL) THEN
        RAISE EXCEPTION 'Rollback 31 would discard or invalidate existing data';
    END IF;
END $$;
DROP TABLE IF EXISTS public.api_principal_usage;
ALTER TABLE public.api_quotas
    DROP COLUMN IF EXISTS queued_jobs,
    DROP COLUMN IF EXISTS principal_requests_per_minute,
    DROP COLUMN IF EXISTS principal_requests_per_day;
DELETE FROM public.schema_migrations WHERE version = 31;
COMMIT;
