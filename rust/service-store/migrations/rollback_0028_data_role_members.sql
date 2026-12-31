BEGIN;
SET LOCAL lock_timeout = '5s';
SET LOCAL row_security = off;
SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
LOCK TABLE public.data_role_members IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF (SELECT max(version) FROM public.schema_migrations) IS DISTINCT FROM 28 THEN
        RAISE EXCEPTION 'Rollback requires migration 28 to be the latest version';
    END IF;
    IF EXISTS (SELECT 1 FROM public.data_role_members) THEN
        RAISE EXCEPTION 'Rollback 28 would discard or invalidate existing data';
    END IF;
END $$;
DROP TABLE IF EXISTS public.data_role_members;
DELETE FROM public.schema_migrations WHERE version = 28;
COMMIT;
