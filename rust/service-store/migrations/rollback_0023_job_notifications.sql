BEGIN;

SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
DROP TRIGGER IF EXISTS jobs_notify_insert ON public.jobs;
DROP TRIGGER IF EXISTS jobs_notify_claimable ON public.jobs;
DROP FUNCTION IF EXISTS public.notify_dataviz_jobs();
DELETE FROM public.schema_migrations WHERE version = 23;

COMMIT;
