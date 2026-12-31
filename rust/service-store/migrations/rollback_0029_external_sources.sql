BEGIN;
SET LOCAL lock_timeout = '5s';
SET LOCAL row_security = off;
SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
LOCK TABLE public.external_source_credentials, public.external_sources IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF (SELECT max(version) FROM public.schema_migrations) IS DISTINCT FROM 29 THEN
        RAISE EXCEPTION 'Rollback requires migration 29 to be the latest version';
    END IF;
    IF EXISTS (SELECT 1 FROM public.external_source_credentials)
        OR EXISTS (SELECT 1 FROM public.external_sources) THEN
        RAISE EXCEPTION 'Rollback 29 would discard or invalidate existing data';
    END IF;
END $$;
DROP TABLE IF EXISTS public.external_source_credentials;
DROP TABLE IF EXISTS public.external_sources;
DELETE FROM public.schema_migrations WHERE version = 29;
COMMIT;
