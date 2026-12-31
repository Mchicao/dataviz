BEGIN;
SET LOCAL lock_timeout = '5s';
SET LOCAL row_security = off;
SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
LOCK TABLE public.principal_emails IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF (SELECT max(version) FROM public.schema_migrations) IS DISTINCT FROM 33 THEN
        RAISE EXCEPTION 'Rollback requires migration 33 to be the latest version';
    END IF;
    IF EXISTS (SELECT 1 FROM public.principal_emails) THEN
        RAISE EXCEPTION 'Rollback 33 would discard or invalidate existing data';
    END IF;
END $$;
DROP TABLE IF EXISTS public.principal_emails;
DELETE FROM public.schema_migrations WHERE version = 33;
COMMIT;
