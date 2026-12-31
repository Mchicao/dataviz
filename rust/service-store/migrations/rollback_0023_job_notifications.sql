BEGIN;

SET LOCAL lock_timeout = '5s';
SET LOCAL row_security = off;
SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
DO $$
BEGIN
    IF (SELECT max(version) FROM public.schema_migrations) IS DISTINCT FROM 23 THEN
        RAISE EXCEPTION 'Rollback requires migration 23 to be the latest version';
    END IF;
END $$;
DROP TRIGGER IF EXISTS jobs_notify_insert ON public.jobs;
DROP TRIGGER IF EXISTS jobs_notify_claimable ON public.jobs;
DROP FUNCTION IF EXISTS public.notify_dataviz_jobs();
DELETE FROM public.schema_migrations WHERE version = 23;

COMMIT;
