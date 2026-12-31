BEGIN;
SET LOCAL lock_timeout = '5s';
SET LOCAL row_security = off;
SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
LOCK TABLE public.upload_links IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF (SELECT max(version) FROM public.schema_migrations) IS DISTINCT FROM 32 THEN
        RAISE EXCEPTION 'Rollback requires migration 32 to be the latest version';
    END IF;
    IF EXISTS (SELECT 1 FROM public.upload_links) THEN
        RAISE EXCEPTION 'Rollback 32 would discard or invalidate existing data';
    END IF;
END $$;
DROP TABLE IF EXISTS public.upload_links;
DELETE FROM public.schema_migrations WHERE version = 32;
COMMIT;
